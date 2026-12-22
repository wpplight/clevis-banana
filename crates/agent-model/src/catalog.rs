use crate::capabilities::ModelCapabilityOverride;

fn entry(
    context_window: u64,
    max_output_tokens: u64,
    vision: bool,
    structured_output: Option<bool>,
    reasoning_supported: bool,
    efforts: &[&str],
) -> ModelCapabilityOverride {
    let input_modalities = if vision {
        vec!["text".to_string(), "image".to_string()]
    } else {
        vec!["text".to_string()]
    };
    ModelCapabilityOverride {
        context_window: Some(context_window),
        max_output_tokens: Some(max_output_tokens),
        tool_calling: Some(true),
        structured_output,
        vision: Some(vision),
        input_modalities: Some(input_modalities),
        reasoning_supported: Some(reasoning_supported),
        reasoning_efforts: Some(if reasoning_supported {
            efforts.iter().map(|value| (*value).to_string()).collect()
        } else {
            Vec::new()
        }),
        thinking_budget: None,
    }
}

/// Built-in offline capability catalog.
///
/// Values are curated from the local dsh/pi-ai model data available in the
/// repository environment; unknown models return `None` and remain unknown.
/// List-response fields and manual overrides always take precedence over this
/// catalog.
pub fn offline_catalog_entry(model_id: &str) -> Option<ModelCapabilityOverride> {
    let normalized = model_id.trim().to_ascii_lowercase();
    let key = normalized.rsplit('/').next().unwrap_or(&normalized);
    let entry = match key {
        "gpt-4.1" | "gpt-4.1-2025-04-14" => entry(1_047_576, 32_768, true, Some(true), false, &[]),
        "gpt-4.1-mini" => entry(1_047_576, 32_768, true, Some(true), false, &[]),
        "gpt-4o" | "gpt-4o-2024-08-06" | "gpt-4o-2024-11-20" => {
            entry(128_000, 16_384, true, Some(true), false, &[])
        }
        "gpt-4o-mini" => entry(128_000, 16_384, true, Some(true), false, &[]),
        "gpt-5" | "gpt-5-mini" | "gpt-5-nano" => entry(
            400_000,
            128_000,
            true,
            Some(true),
            true,
            &["minimal", "low", "medium", "high"],
        ),
        "gpt-5-pro" => entry(400_000, 128_000, true, Some(true), true, &["high"]),
        "gpt-5.1" => entry(
            400_000,
            128_000,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high"],
        ),
        "gpt-5.2" => entry(
            400_000,
            128_000,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high", "xhigh"],
        ),
        "gpt-5.3-codex" => entry(
            400_000,
            128_000,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high", "xhigh"],
        ),
        "gpt-5.4" => entry(
            272_000,
            128_000,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high", "xhigh"],
        ),
        "gpt-5.4-mini" | "gpt-5.4-nano" => entry(
            400_000,
            128_000,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high", "xhigh"],
        ),
        "gpt-5.4-pro" => entry(
            1_050_000,
            128_000,
            true,
            Some(true),
            true,
            &["medium", "high", "xhigh"],
        ),
        "gpt-5.5" => entry(
            272_000,
            128_000,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high", "xhigh"],
        ),
        "gpt-5.5-pro" => entry(
            1_050_000,
            128_000,
            true,
            Some(true),
            true,
            &["medium", "high", "xhigh"],
        ),
        "o3" | "o3-pro" => entry(
            200_000,
            100_000,
            true,
            Some(true),
            true,
            &["low", "medium", "high"],
        ),
        "claude-haiku-4-5"
        | "claude-haiku-4-5-20251001"
        | "claude-opus-4-5"
        | "claude-opus-4-5-20251101" => entry(
            200_000,
            64_000,
            true,
            None,
            true,
            &["off", "minimal", "low", "medium", "high"],
        ),
        "claude-opus-4-6" | "claude-sonnet-4-6" => entry(
            1_000_000,
            128_000,
            true,
            None,
            true,
            &["off", "minimal", "low", "medium", "high", "max"],
        ),
        "claude-opus-4-7" | "claude-opus-4-8" | "claude-opus-5" | "claude-sonnet-5" => entry(
            1_000_000,
            128_000,
            true,
            None,
            true,
            &["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        ),
        "claude-sonnet-5-5" => entry(
            1_000_000,
            128_000,
            true,
            None,
            true,
            &["low", "medium", "high", "xhigh", "max"],
        ),
        "claude-haiku-5-5" => entry(
            1_000_000,
            128_000,
            true,
            None,
            true,
            &["off", "low", "medium", "high", "xhigh", "max"],
        ),
        "claude-fable-5" | "claude-fable-5-1" | "claude-fable-5-2" => entry(
            1_000_000,
            128_000,
            true,
            None,
            true,
            &["minimal", "low", "medium", "high", "xhigh", "max"],
        ),
        "gemini-2.5-flash" | "gemini-2.5-flash-lite" | "gemini-2.5-pro" => entry(
            1_048_576,
            65_536,
            true,
            Some(true),
            true,
            &["off", "minimal", "low", "medium", "high"],
        ),
        "gemini-3-flash-preview"
        | "gemini-3.1-flash-lite"
        | "gemini-3.5-flash"
        | "gemini-3.5-flash-lite"
        | "gemini-3.6-flash"
        | "gemini-flash-latest"
        | "gemini-flash-lite-latest" => entry(
            1_048_576,
            65_536,
            true,
            Some(true),
            true,
            &["off", "minimal", "low", "medium", "high"],
        ),
        "gemini-3.1-pro-preview"
        | "gemini-3.1-pro-preview-customtools"
        | "gemini-3.7-flash"
        | "gemini-3.8-flash"
        | "gemini-pro-latest" => entry(
            1_048_576,
            65_536,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high"],
        ),
        "gemini-4-argon" | "gemini-4-carbon" => entry(
            1_048_576,
            32_768,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high"],
        ),
        "gemini-4-hydrogen" | "gemini-4-neon" => entry(
            1_048_576,
            65_536,
            true,
            Some(true),
            true,
            &["off", "low", "medium", "high", "xhigh"],
        ),
        "deepseek-flash" => entry(
            1_000_000,
            384_000,
            true,
            Some(true),
            true,
            &["off", "low", "high", "max"],
        ),
        "deepseek-v4-pro" => entry(
            1_000_000,
            384_000,
            false,
            Some(true),
            true,
            &["off", "high", "max"],
        ),
        _ => return None,
    };
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_matches_exact_and_prefixed_model_ids() {
        let direct = offline_catalog_entry("gpt-5").unwrap();
        let prefixed = offline_catalog_entry("openai/gpt-5").unwrap();
        assert_eq!(direct, prefixed);
        assert_eq!(direct.context_window, Some(400_000));
        assert_eq!(direct.max_output_tokens, Some(128_000));
        assert!(direct
            .reasoning_efforts
            .unwrap()
            .contains(&"high".to_string()));
        assert!(offline_catalog_entry("unknown-model").is_none());
    }
}
