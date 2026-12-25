use super::*;
use clevis_ui::{
    UiAlign, UiAnchor, UiAnimation, UiButtonShape, UiContribution, UiEasing, UiElevation, UiIcon,
    UiImageFit, UiNode, UiScrollAxis, UiSlot, UiTextStyle, UiTone, UiToolStatus,
};

fn message_count_label(count: usize) -> String {
    match count {
        0 => "No messages yet".into(),
        1 => "1 message".into(),
        other => format!("{other} messages"),
    }
}

fn worked_for_label(ms: u64) -> String {
    if ms >= 10_000 {
        format!("Worked for {}s", ms / 1000)
    } else if ms >= 1000 {
        format!("Worked for {:.1}s", ms as f32 / 1000.0)
    } else {
        format!("Worked for {}ms", ms.max(1))
    }
}

fn initials_for(label: &str) -> String {
    let mut out = String::new();
    for word in label.split_whitespace() {
        if let Some(ch) = word.chars().find(|ch| ch.is_alphanumeric()) {
            out.extend(ch.to_uppercase());
            if out.chars().count() >= 2 {
                break;
            }
        }
    }
    if out.is_empty() {
        "PS".into()
    } else {
        out
    }
}

fn status_icon_and_tone(status: &str) -> (UiIcon, UiTone) {
    match status {
        "completed" => (UiIcon::Check, UiTone::Success),
        "running" | "stopping" | "ready" => (UiIcon::Clock, UiTone::Info),
        "awaiting_confirmation" => (UiIcon::Alert, UiTone::Warning),
        "denied" | "error" | "cancelled" | "timeout" | "max_steps" => {
            (UiIcon::Alert, UiTone::Danger)
        }
        _ => (UiIcon::Info, UiTone::Neutral),
    }
}

/// Text budget for the rendered message list. clevis-ui caps all text in a
/// contribution at 64 KiB; keeping message text/reasoning/results within this
/// budget leaves room for the surrounding chrome even with 30 long messages.
const MAX_UI_TEXT_BUDGET: usize = 48 * 1024;

fn compact_preview(text: &str, max_bytes: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_bytes(&collapsed, max_bytes)
}

fn tool_arguments_preview(arguments: &Value, max_bytes: usize) -> String {
    match arguments {
        Value::Null => "no arguments".into(),
        Value::Object(map) if map.is_empty() => "no arguments".into(),
        other => compact_preview(
            &serde_json::to_string(other).unwrap_or_else(|_| "{}".into()),
            max_bytes,
        ),
    }
}

fn take_budget(budget: &mut usize, max_cap: usize) -> usize {
    let remaining = *budget;
    if remaining < 16 {
        return 0;
    }
    let allowed = remaining.min(max_cap);
    *budget = remaining.saturating_sub(allowed);
    allowed
}

fn tool_call_node(
    id: String,
    name: &str,
    arguments_preview: &str,
    status: UiToolStatus,
    duration_ms: Option<u64>,
    result: Option<&str>,
    budget: &mut usize,
) -> Option<UiNode> {
    let name = if name.trim().is_empty() {
        "tool"
    } else {
        name.trim()
    };
    let name_len = name.len().min(60);
    if take_budget(budget, name_len) == 0 {
        return None;
    }
    let summary_cap = take_budget(budget, arguments_preview.len().min(240));
    if summary_cap == 0 {
        return None;
    }
    let summary = if arguments_preview.trim().is_empty() {
        "no arguments".to_string()
    } else {
        truncate_bytes(arguments_preview.trim(), summary_cap)
    };
    let detail = result
        .map(|text| compact_preview(text, MAX_TOOL_RESULT_BYTES))
        .filter(|text| !text.is_empty())
        .and_then(|full| {
            let cap = take_budget(budget, full.len().min(MAX_TOOL_RESULT_BYTES));
            if cap == 0 {
                None
            } else {
                Some(truncate_bytes(&full, cap))
            }
        });
    Some(UiNode::ToolCallCard {
        id,
        name: truncate_bytes(name, 60),
        summary,
        status,
        duration_ms: duration_ms.and_then(|ms| u32::try_from(ms).ok()),
        detail,
        action: None,
        payload: None,
    })
}

fn tool_call_status(status: &str, running: bool) -> UiToolStatus {
    match status {
        "completed" => UiToolStatus::Success,
        "error" => UiToolStatus::Error,
        _ if running => UiToolStatus::Running,
        _ => UiToolStatus::Pending,
    }
}

fn message_card_node(
    id: &str,
    message: &ChatMessageView,
    max_width: u16,
    padding: u8,
    running: bool,
    budget: &mut usize,
) -> Option<UiNode> {
    let is_user = message.role == "user";
    let mut children = Vec::new();
    if is_user {
        let text = message.text.trim();
        if !text.is_empty() {
            let cap = take_budget(budget, MAX_UI_MESSAGE_BYTES);
            if cap > 0 {
                children.push(UiNode::Text {
                    id: format!("{id}.text"),
                    text: truncate_bytes(text, cap),
                    style: UiTextStyle::Body,
                });
            }
        }
    } else {
        let text = message.text.trim();
        let reasoning = message.reasoning.trim();
        let text_cap = if text.is_empty() {
            0
        } else {
            take_budget(budget, MAX_UI_MESSAGE_BYTES)
        };
        let reasoning_cap = if reasoning.is_empty() {
            0
        } else {
            take_budget(budget, MAX_UI_MESSAGE_BYTES)
        };
        if text_cap > 0 || reasoning_cap > 0 {
            children.push(UiNode::Markdown {
                id: format!("{id}.markdown"),
                text: if text_cap > 0 {
                    truncate_bytes(text, text_cap)
                } else {
                    String::new()
                },
                compact: true,
                reasoning: if reasoning_cap > 0 {
                    Some(truncate_bytes(reasoning, reasoning_cap))
                } else {
                    None
                },
                reasoning_ms: None,
            });
        }
        for (index, call) in message.tool_calls.iter().enumerate() {
            let arguments = tool_arguments_preview(&call.arguments, 200);
            if let Some(node) = tool_call_node(
                format!("{id}.tool.{index}"),
                &call.name,
                &arguments,
                tool_call_status(&call.status, running),
                call.duration_ms,
                call.result.as_deref(),
                budget,
            ) {
                children.push(node);
            }
        }
    }
    for (index, image) in message.images.iter().enumerate() {
        if let Some(uri) = image.data_uri.as_deref() {
            children.push(UiNode::Image {
                id: format!("{id}.image.{index}"),
                src: uri.to_string(),
                alt: Some("Attached image".into()),
                fit: UiImageFit::Contain,
                width: Some(240),
                height: Some(160),
                action: None,
                payload: None,
            });
        } else {
            children.push(UiNode::Text {
                id: format!("{id}.image.{index}"),
                text: format!("[image {}]", truncate_bytes(&image.key, 60)),
                style: UiTextStyle::Small,
            });
        }
    }
    if children.is_empty() {
        return None;
    }
    if is_user {
        Some(UiNode::Card {
            id: id.into(),
            title: None,
            subtitle: None,
            tone: None,
            padding: Some(padding),
            elevation: UiElevation::Low,
            max_width: Some(max_width),
            align: Some(UiAlign::End),
            selected: false,
            action: None,
            payload: None,
            children,
        })
    } else {
        // Assistant replies render directly on the page background: no card
        // border, tinted fill or shadow, only a modest content inset.
        Some(UiNode::Pane {
            id: id.into(),
            padding: Some(padding),
            padding_bottom: None,
            gap: Some(2),
            grow: false,
            children,
        })
    }
}

fn stream_tool_calls_uncommitted(
    messages: &[ChatMessageView],
    stream: &model_ui::ModelStreamView,
) -> Vec<model_ui::ModelStreamToolCall> {
    let last_assistant = messages.iter().rev().find(|message| {
        message.role == "assistant"
            && (!message.text.trim().is_empty()
                || !message.reasoning.trim().is_empty()
                || !message.tool_calls.is_empty())
    });
    let Some(last_assistant) = last_assistant else {
        return stream.tool_calls.clone();
    };
    stream
        .tool_calls
        .iter()
        .filter(|call| {
            let arguments = call.arguments.trim();
            let parsed = serde_json::from_str::<Value>(arguments).ok();
            let committed = last_assistant.tool_calls.iter().any(|known| {
                let id_match = call
                    .id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .map(|id| known.id == id)
                    .unwrap_or(false);
                let name_match = !call.name.is_empty() && known.name == call.name;
                let args_match = arguments.is_empty()
                    || parsed
                        .as_ref()
                        .map(|value| *value == known.arguments)
                        .unwrap_or(true);
                id_match || (name_match && args_match)
            });
            !committed
        })
        .cloned()
        .collect()
}

fn stream_already_committed(
    messages: &[ChatMessageView],
    stream: &model_ui::ModelStreamView,
) -> bool {
    if stream.phase != "completed" {
        return false;
    }
    let stream_text = stream.text.trim();
    let stream_reasoning = stream.reasoning.trim();
    if stream_text.is_empty() && stream_reasoning.is_empty() && stream.tool_calls.is_empty() {
        return false;
    }
    let Some(last_assistant) = messages.iter().rev().find(|message| {
        message.role == "assistant"
            && (!message.text.trim().is_empty()
                || !message.reasoning.trim().is_empty()
                || !message.tool_calls.is_empty())
    }) else {
        return false;
    };
    if !stream_text.is_empty() && last_assistant.text.trim() != stream_text {
        return false;
    }
    if !stream_reasoning.is_empty() && last_assistant.reasoning.trim() != stream_reasoning {
        return false;
    }
    if !stream_tool_calls_uncommitted(messages, stream).is_empty() {
        return false;
    }
    if stream_text.is_empty() && stream_reasoning.is_empty() {
        return !last_assistant.tool_calls.is_empty();
    }
    true
}

fn streaming_bubble_card(
    id: &str,
    stream: &model_ui::ModelStreamView,
    messages: &[ChatMessageView],
    padding: u8,
) -> UiNode {
    let text = stream.text.trim();
    let reasoning = stream.reasoning.trim();
    let stream_calls = stream_tool_calls_uncommitted(messages, stream);
    let mut children = Vec::new();
    if !text.is_empty() || !reasoning.is_empty() {
        children.push(UiNode::Markdown {
            id: format!("{id}.markdown"),
            text: truncate_bytes(text, MAX_UI_MESSAGE_BYTES),
            compact: true,
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(truncate_bytes(reasoning, MAX_UI_MESSAGE_BYTES))
            },
            reasoning_ms: None,
        });
    }
    for (index, call) in stream_calls.iter().enumerate() {
        let arguments = match serde_json::from_str::<Value>(call.arguments.trim()) {
            Ok(value) => tool_arguments_preview(&value, 200),
            Err(_) => compact_preview(call.arguments.trim(), 200),
        };
        let mut budget = MAX_UI_MESSAGE_BYTES;
        if let Some(node) = tool_call_node(
            format!("{id}.tool.{index}"),
            &call.name,
            &arguments,
            UiToolStatus::Running,
            None,
            None,
            &mut budget,
        ) {
            children.push(node);
        }
    }
    UiNode::Pane {
        id: id.into(),
        padding: Some(padding),
        padding_bottom: None,
        gap: Some(2),
        grow: false,
        children,
    }
}

fn message_cards(
    messages: &[ChatMessageView],
    prefix: &str,
    limit: usize,
    max_width: u16,
    padding: u8,
    running: bool,
) -> Vec<UiNode> {
    let skip = messages.len().saturating_sub(limit);
    let displayed = messages.len().saturating_sub(skip);
    let mut budget = MAX_UI_TEXT_BUDGET;
    let mut nodes: Vec<UiNode> = Vec::new();
    for position in (0..displayed).rev() {
        if budget < 64 {
            break;
        }
        let message = &messages[skip + position];
        if let Some(node) = message_card_node(
            &format!("{prefix}.{}", position + 1),
            message,
            max_width,
            padding,
            running,
            &mut budget,
        ) {
            nodes.push(node);
        }
    }
    nodes.reverse();
    nodes
}

fn error_card(
    id: &str,
    text_id: &str,
    text: String,
    tone: UiTone,
    padding: u8,
    elevation: UiElevation,
) -> UiNode {
    UiNode::Card {
        id: id.into(),
        title: None,
        subtitle: None,
        tone: Some(tone),
        padding: Some(padding),
        elevation,
        max_width: None,
        align: None,
        selected: false,
        action: None,
        payload: None,
        children: vec![UiNode::Text {
            id: text_id.into(),
            text,
            style: UiTextStyle::Small,
        }],
    }
}

pub(super) fn build_sidebar_contribution(
    ui: &UiState,
    bridge_error: Option<&str>,
) -> UiContribution {
    let mut children = Vec::new();
    children.push(UiNode::Row {
        id: "banana.sidebar.header".into(),
        gap: Some(3),
        children: vec![
            UiNode::Image {
                id: "banana.sidebar.avatar".into(),
                src: banana_png_uri().into(),
                alt: Some("Super Banana agent".into()),
                fit: UiImageFit::Contain,
                width: Some(40),
                height: Some(40),
                action: Some("session.banana".into()),
                payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
            },
            UiNode::Column {
                id: "banana.sidebar.header_text".into(),
                gap: Some(0),
                children: vec![
                    UiNode::Text {
                        id: "banana.sidebar.title".into(),
                        text: "Super Banana".into(),
                        style: UiTextStyle::Heading,
                    },
                    UiNode::Text {
                        id: "banana.sidebar.subtitle".into(),
                        text: "Super agent for Clevis".into(),
                        style: UiTextStyle::Muted,
                    },
                ],
            },
        ],
    });
    let banana_status = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .map(|chat| chat.status.clone())
        .unwrap_or_else(|| "ready".into());
    children.push(UiNode::ListItem {
        id: "banana.sidebar.banana".into(),
        title: "Banana chat".into(),
        subtitle: Some("Direct Super Banana session".into()),
        badge: Some(truncate_bytes(display_status(&banana_status), 24)),
        badge_tone: tone_for_chat_status(&banana_status),
        icon: Some(UiIcon::Sparkle),
        action: "session.banana".into(),
        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
        selected: ui.active_session_id == BANANA_SINGLETON_SESSION_ID,
        disabled: false,
        depth: None,
    });
    children.push(UiNode::Divider {
        id: "banana.sidebar.divider.top".into(),
    });
    let list_start = children.len();
    let normal_sessions = ui
        .sessions
        .iter()
        .filter(|session| session.preset == AgentPreset::Normal)
        .count();
    children.push(UiNode::SectionHeader {
        id: "banana.sidebar.projects.header".into(),
        title: "Projects".into(),
        icon: Some(UiIcon::Folder),
        trailing: Some(format!("{normal_sessions}")),
        action: None,
        payload: None,
    });
    if ui.workspaces.is_empty() {
        children.push(UiNode::EmptyState {
            id: "banana.sidebar.workspaces_empty".into(),
            icon: Some(UiIcon::FolderOpen),
            title: "No project workspaces yet".into(),
            description: Some("Register a workspace to start normal project sessions.".into()),
            action_label: None,
            action: None,
            payload: None,
        });
    } else {
        for (workspace_index, workspace) in ui.workspaces.iter().enumerate() {
            children.push(UiNode::Row {
                id: format!("banana.sidebar.ws.{workspace_index}.header"),
                gap: Some(2),
                children: vec![
                    UiNode::Icon {
                        id: format!("banana.sidebar.ws.{workspace_index}.icon"),
                        icon: UiIcon::FolderOpen,
                        size: Some(14),
                        tone: UiTone::Info,
                        action: None,
                        payload: None,
                    },
                    UiNode::Text {
                        id: format!("banana.sidebar.ws.{workspace_index}.name"),
                        text: truncate_bytes(&workspace.name, 80),
                        style: UiTextStyle::Strong,
                    },
                    UiNode::Spacer {
                        id: format!("banana.sidebar.ws.{workspace_index}.spacer"),
                        size: None,
                        grow: true,
                    },
                    UiNode::IconButton {
                        id: format!("banana.sidebar.ws.{workspace_index}.new"),
                        icon: UiIcon::Plus,
                        label: "New chat".into(),
                        action: "session.new".into(),
                        payload: Some(json!({"workspace_id": workspace.id})),
                        tone: UiTone::Neutral,
                        size: Some(24),
                        shape: UiButtonShape::Rounded,
                        selected: false,
                        disabled: false,
                    },
                ],
            });
            let sessions: Vec<&SessionView> = ui
                .sessions
                .iter()
                .filter(|session| session.workspace_id.as_deref() == Some(workspace.id.as_str()))
                .collect();
            if sessions.is_empty() {
                children.push(UiNode::Text {
                    id: format!("banana.sidebar.ws.{workspace_index}.empty"),
                    text: "No sessions yet · start a new chat".into(),
                    style: UiTextStyle::Small,
                });
            }
            for (session_index, session) in sessions.iter().enumerate() {
                let selected = ui.active_session_id == session.id;
                let title = session
                    .name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| session.id.clone());
                let status = ui
                    .chats
                    .get(&session.id)
                    .map(|chat| chat.status.clone())
                    .unwrap_or_else(|| "ready".into());
                children.push(UiNode::ListRow {
                    id: format!("banana.sidebar.ws.{workspace_index}.session.{session_index}"),
                    title: truncate_bytes(&title, 80),
                    subtitle: Some(truncate_bytes(&session.id, 140)),
                    icon: Some(UiIcon::Chat),
                    trailing: Some(truncate_bytes(display_status(&status), 24)),
                    trailing_tone: if selected {
                        tone_for_chat_status(&status)
                    } else {
                        UiTone::Neutral
                    },
                    status: None,
                    action: "session.select".into(),
                    payload: Some(json!({"session_id": session.id})),
                    selected,
                    disabled: false,
                    depth: None,
                });
            }
        }
    }
    if let Some(error) = &ui.workspace_error {
        children.push(error_card(
            "banana.sidebar.workspace_error_card",
            "banana.sidebar.workspace_error",
            format!("Workspace error: {}", truncate_bytes(error, 500)),
            UiTone::Danger,
            8,
            UiElevation::Flat,
        ));
    }
    if let Some(error) = bridge_error {
        children.push(error_card(
            "banana.sidebar.bridge_error_card",
            "banana.sidebar.bridge_error",
            format!("Bridge error: {}", truncate_bytes(error, 500)),
            UiTone::Danger,
            8,
            UiElevation::Flat,
        ));
    }
    // Projects/sessions scroll inside the column; settings and the footer stay
    // pinned to the bottom of the full-bleed pane.
    let list_children = children.split_off(list_start);
    children.push(UiNode::Scroll {
        id: "banana.sidebar.scroll".into(),
        axis: UiScrollAxis::Vertical,
        grow: true,
        children: vec![UiNode::Column {
            id: "banana.sidebar.list".into(),
            gap: Some(2),
            children: list_children,
        }],
    });
    // The shell's bottom-left gear orb is the single settings entry. The
    // sidebar intentionally has no Settings row; padding_bottom keeps the
    // scrollable project list from sliding under the gear orb.
    let root = UiNode::Pane {
        id: "banana.sidebar.root".into(),
        padding: Some(16),
        padding_bottom: Some(84),
        gap: Some(2),
        grow: true,
        children,
    };
    home_contribution(
        SIDEBAR_SURFACE_ID,
        "Banana Workspace",
        UiSlot::Left,
        10,
        UiChrome::Bleed,
        root,
    )
}

fn model_text_input(
    id: &str,
    label: &str,
    placeholder: &str,
    value: Option<String>,
    field: &str,
    autofocus: bool,
) -> UiNode {
    UiNode::TextInput {
        id: id.into(),
        label: Some(label.into()),
        placeholder: Some(placeholder.into()),
        value,
        action: "model.draft".into(),
        change_action: Some("model.draft".into()),
        payload: Some(json!({"field": field})),
        disabled: false,
        autofocus,
        escape_action: None,
        image_paste_action: None,
        live_change: false,
    }
}

fn build_model_config_scroll(ui: &UiState) -> UiNode {
    let model = &ui.model;
    let draft = &model.draft;
    let mut panel_children = Vec::new();
    panel_children.push(UiNode::Row {
        id: "banana.model.config.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Text {
                id: "banana.model.config.title".into(),
                text: "Model provider".into(),
                style: UiTextStyle::Heading,
            },
            UiNode::Spacer {
                id: "banana.model.config.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Button {
                id: "banana.model.refresh_button".into(),
                label: "Refresh".into(),
                action: "model.refresh".into(),
                payload: None,
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: true,
            },
        ],
    });
    panel_children.push(UiNode::Text {
        id: "banana.model.config.source".into(),
        text: format!(
            "Config source: {} · default provider: {} · persisted: {}",
            if model.source.is_empty() {
                "unknown"
            } else {
                &model.source
            },
            model.default_provider.as_deref().unwrap_or("none"),
            if model.persisted { "yes" } else { "no" }
        ),
        style: UiTextStyle::Small,
    });
    if let Some(error) = &model.error {
        panel_children.push(error_card(
            "banana.model.error_panel",
            "banana.model.error",
            truncate_bytes(error, 900),
            UiTone::Danger,
            8,
            UiElevation::Flat,
        ));
    }
    if let Some(notice) = &model.notice {
        panel_children.push(UiNode::Text {
            id: "banana.model.notice".into(),
            text: truncate_bytes(notice, 400),
            style: UiTextStyle::Small,
        });
    }
    let default_name = model
        .default_provider
        .as_deref()
        .or_else(|| model.config_doc.get("default").and_then(Value::as_str))
        .unwrap_or("none");
    let default_config = model
        .config_doc
        .get("providers")
        .and_then(|providers| providers.get(default_name));
    let default_model = default_config
        .and_then(|provider| provider.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.trim().is_empty())
        .unwrap_or("no model");
    let default_effort = default_config
        .and_then(|provider| provider.get("default_effort"))
        .and_then(Value::as_str)
        .filter(|effort| !effort.trim().is_empty())
        .unwrap_or("default effort");
    panel_children.push(UiNode::Text {
        id: "banana.model.default_route".into(),
        text: format!(
            "Default route: {default_name} · {default_model} · {default_effort} (saving a provider makes it the default)"
        ),
        style: UiTextStyle::Small,
    });
    if let Some(test) = &model.test_result {
        panel_children.push(UiNode::Card {
            id: "banana.model.test_result_card".into(),
            title: None,
            subtitle: None,
            tone: Some(if test.ok {
                UiTone::Success
            } else {
                UiTone::Danger
            }),
            padding: Some(8),
            elevation: UiElevation::Flat,
            max_width: None,
            align: None,
            selected: false,
            action: None,
            payload: None,
            children: vec![UiNode::Text {
                id: "banana.model.test_result".into(),
                text: format!(
                    "Connection test ({}) {}ms: {}",
                    test.provider, test.latency_ms, test.message
                ),
                style: UiTextStyle::Small,
            }],
        });
    }

    let provider_names: Vec<String> = model
        .config_doc
        .get("providers")
        .and_then(Value::as_object)
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();
    let mut provider_buttons = vec![UiNode::Text {
        id: "banana.model.providers.label".into(),
        text: "Providers".into(),
        style: UiTextStyle::Small,
    }];
    for (index, name) in provider_names.iter().enumerate() {
        provider_buttons.push(UiNode::Button {
            id: format!("banana.model.provider.{index}"),
            label: truncate_bytes(name, 40),
            action: "model.edit.provider".into(),
            payload: Some(json!({"provider": name})),
            tone: UiTone::Neutral,
            selected: model.editing.as_deref() == Some(name.as_str()),
            disabled: false,
            compact: true,
        });
    }
    provider_buttons.push(UiNode::Button {
        id: "banana.model.provider.new".into(),
        label: "New provider".into(),
        action: "model.edit.new".into(),
        payload: None,
        tone: UiTone::Info,
        selected: model.editing.as_deref() == Some(""),
        disabled: false,
        compact: true,
    });
    panel_children.push(UiNode::Row {
        id: "banana.model.providers".into(),
        gap: Some(2),
        children: provider_buttons,
    });

    let editing_config = model
        .editing
        .as_deref()
        .and_then(|name| model.config_doc.get("providers").and_then(|p| p.get(name)));
    let has_stored_key = editing_config
        .and_then(|provider| provider.get("has_api_key"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let stored_headers_note = editing_config
        .and_then(|provider| provider.get("headers"))
        .and_then(Value::as_object)
        .map(|headers| {
            headers
                .iter()
                .map(|(name, value)| format!("{}: {}", name, value.as_str().unwrap_or("<stored>")))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "none".into());

    let mut kind_children = vec![UiNode::Text {
        id: "banana.model.kind.label".into(),
        text: "Protocol".into(),
        style: UiTextStyle::Small,
    }];
    for (kind, label) in [
        ("openai_chat_completions", "OpenAI Chat"),
        ("openai_responses", "OpenAI Responses"),
        ("anthropic_messages", "Anthropic"),
        ("google_gemini", "Gemini"),
    ] {
        kind_children.push(UiNode::Button {
            id: format!("banana.model.kind.{kind}"),
            label: label.into(),
            action: "model.kind".into(),
            payload: Some(json!({"kind": kind})),
            tone: UiTone::Neutral,
            selected: draft.kind == kind,
            disabled: false,
            compact: true,
        });
    }
    panel_children.push(UiNode::Row {
        id: "banana.model.kinds".into(),
        gap: Some(2),
        children: kind_children,
    });

    panel_children.push(model_text_input(
        "banana.model.field.name",
        "Provider id",
        "e.g. magpie or openai",
        Some(draft.name.clone()),
        "name",
        false,
    ));
    panel_children.push(model_text_input(
        "banana.model.field.base_url",
        "Base URL",
        "https://api.openai.com/v1",
        Some(draft.base_url.clone()),
        "base_url",
        false,
    ));
    panel_children.push(model_text_input(
        "banana.model.field.api_key_env",
        "API key env var",
        "e.g. OPENAI_API_KEY (preferred over storing a key)",
        Some(draft.api_key_env.clone()),
        "api_key_env",
        false,
    ));
    panel_children.push(model_text_input(
        "banana.model.field.api_key",
        "API key",
        if has_stored_key {
            "Stored key present — leave blank to keep"
        } else {
            "Enter API key (stored on host, never shown in chat)"
        },
        if model.api_key_clear_toggle {
            Some(String::new())
        } else {
            None
        },
        "api_key",
        false,
    ));
    panel_children.push(model_text_input(
        "banana.model.field.model",
        "Model",
        "e.g. opencode-go/deepseek-v4.1-flash-free",
        Some(draft.model.clone()),
        "model",
        false,
    ));
    panel_children.push(UiNode::Text {
        id: "banana.model.headers.current".into(),
        text: format!(
            "Current headers: {}",
            truncate_bytes(&stored_headers_note, 300)
        ),
        style: UiTextStyle::Small,
    });
    panel_children.push(model_text_input(
        "banana.model.field.headers",
        "Custom headers (JSON, optional)",
        "{\"X-Custom-Header\":\"value\"} — leave blank to keep stored headers",
        if draft.headers_json.is_empty() {
            None
        } else {
            Some(draft.headers_json.clone())
        },
        "headers",
        false,
    ));

    let draft_levels: Vec<String> = model
        .discovered
        .iter()
        .find(|item| item.id == draft.model)
        .map(|item| item.efforts.clone())
        .unwrap_or_default();
    let mut effort_children = vec![UiNode::Text {
        id: "banana.model.draft.effort.label".into(),
        text: "Default effort".into(),
        style: UiTextStyle::Small,
    }];
    if draft_levels.is_empty() {
        effort_children.push(UiNode::Text {
            id: "banana.model.draft.effort.empty".into(),
            text: "No reasoning-effort levels reported by the model catalog; run Discover models for this provider first.".into(),
            style: UiTextStyle::Small,
        });
        if !draft.effort.trim().is_empty() {
            effort_children.push(UiNode::Button {
                id: "banana.model.draft.effort.clear".into(),
                label: format!("Clear configured default ({})", draft.effort.trim()),
                action: "model.draft.effort".into(),
                payload: Some(json!({"effort": ""})),
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: true,
            });
        }
    } else {
        for (index, level) in draft_levels.iter().enumerate() {
            effort_children.push(UiNode::Button {
                id: format!("banana.model.draft.effort.{index}"),
                label: level.clone(),
                action: "model.draft.effort".into(),
                payload: Some(json!({"effort": level})),
                tone: UiTone::Neutral,
                selected: draft.effort == *level,
                disabled: false,
                compact: true,
            });
        }
        effort_children.push(UiNode::Button {
            id: "banana.model.draft.effort.none".into(),
            label: "Model default (no override)".into(),
            action: "model.draft.effort".into(),
            payload: Some(json!({"effort": ""})),
            tone: UiTone::Neutral,
            selected: draft.effort.trim().is_empty(),
            disabled: false,
            compact: true,
        });
    }
    panel_children.push(UiNode::Row {
        id: "banana.model.draft.efforts".into(),
        gap: Some(2),
        children: effort_children,
    });

    let provider_key = if !draft.name.trim().is_empty() {
        draft.name.trim().to_string()
    } else {
        model.editing.clone().unwrap_or_default()
    };
    let redaction_on = model
        .config_doc
        .get("providers")
        .and_then(|providers| providers.get(&provider_key))
        .and_then(|provider| provider.get("redaction_enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    panel_children.push(UiNode::Row {
        id: "banana.model.config.actions".into(),
        gap: Some(2),
        children: vec![
            UiNode::Button {
                id: "banana.model.save".into(),
                label: "Save provider".into(),
                action: "model.save".into(),
                payload: None,
                tone: UiTone::Info,
                selected: false,
                disabled: false,
                compact: false,
            },
            UiNode::Button {
                id: "banana.model.discover".into(),
                label: "Discover models".into(),
                action: "model.discover".into(),
                payload: None,
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: false,
            },
            UiNode::Button {
                id: "banana.model.test".into(),
                label: "Test connection".into(),
                action: "model.test".into(),
                payload: Some(json!({
                    "provider": provider_key,
                    "model": draft.model,
                })),
                tone: UiTone::Neutral,
                selected: false,
                disabled: provider_key.is_empty(),
                compact: false,
            },
            UiNode::Button {
                id: "banana.model.redaction".into(),
                label: format!(
                    "Outbound redaction: {}",
                    if redaction_on { "On" } else { "Off" }
                ),
                action: "model.redaction.toggle".into(),
                payload: Some(json!({"provider": provider_key})),
                tone: if redaction_on {
                    UiTone::Success
                } else {
                    UiTone::Neutral
                },
                selected: false,
                disabled: provider_key.is_empty(),
                compact: false,
            },
            UiNode::Button {
                id: "banana.model.delete".into(),
                label: "Delete provider".into(),
                action: "model.delete_provider".into(),
                payload: Some(json!({"provider": provider_key})),
                tone: UiTone::Danger,
                selected: false,
                disabled: provider_key.is_empty() || provider_names.len() <= 1,
                compact: false,
            },
            UiNode::Spacer {
                id: "banana.model.config.actions.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Text {
                id: "banana.model.discover_status".into(),
                text: model
                    .discover_error
                    .clone()
                    .or_else(|| model.discover_notice.clone())
                    .map(|text| truncate_bytes(&text, 180))
                    .unwrap_or_default(),
                style: UiTextStyle::Small,
            },
        ],
    });

    if !model.discovered.is_empty() {
        let mut discovered_children = vec![UiNode::Text {
            id: "banana.model.discovered.title".into(),
            text: format!(
                "Discovered models ({}) — click to use",
                model.discovered.len()
            ),
            style: UiTextStyle::Small,
        }];
        for (index, item) in model.discovered.iter().take(12).enumerate() {
            let mut label = if let Some(display) = &item.display_name {
                if !display.trim().is_empty() && display != &item.id {
                    format!("{} ({})", display, item.id)
                } else {
                    item.id.clone()
                }
            } else {
                item.id.clone()
            };
            if !item.efforts.is_empty() {
                label.push_str(&format!(" · efforts: {}", item.efforts.join("/")));
            }
            discovered_children.push(UiNode::Button {
                id: format!("banana.model.discovered.{index}"),
                label: truncate_bytes(&label, 96),
                action: "model.pick_model".into(),
                payload: Some(json!({"model": item.id})),
                tone: UiTone::Neutral,
                selected: draft.model == item.id,
                disabled: false,
                compact: true,
            });
        }
        panel_children.push(UiNode::Column {
            id: "banana.model.discovered".into(),
            gap: Some(1),
            children: discovered_children,
        });
    }

    UiNode::Card {
        id: "banana.model.config_panel".into(),
        title: None,
        subtitle: None,
        tone: None,
        padding: Some(12),
        elevation: UiElevation::Low,
        max_width: None,
        align: None,
        selected: false,
        action: None,
        payload: None,
        children: panel_children,
    }
}

/// Full Models settings category surface contributed to the Clevis settings
/// shell (`window: "settings"`, `category: "models"`).
pub(super) fn build_models_contribution(
    ui: &UiState,
    bridge_error: Option<&str>,
) -> UiContribution {
    let mut children = vec![
        UiNode::Row {
            id: "banana.models.header".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.models.title".into(),
                    text: "Models".into(),
                    style: UiTextStyle::Heading,
                },
                UiNode::Spacer {
                    id: "banana.models.header.spacer".into(),
                    size: None,
                    grow: true,
                },
                UiNode::Badge {
                    id: "banana.models.persisted".into(),
                    text: if ui.model.persisted {
                        "stored in /common/storage".into()
                    } else {
                        "using plugin config".into()
                    },
                    tone: if ui.model.persisted {
                        UiTone::Success
                    } else {
                        UiTone::Warning
                    },
                },
            ],
        },
        UiNode::Text {
            id: "banana.models.subtitle".into(),
            text: "Provider routes, base URLs, API keys, model discovery, custom headers, default provider/model/effort and outbound redaction. Configuration persists through /common/storage; secrets and pasted image bytes are never placed in chat messages or logs.".into(),
            style: UiTextStyle::Small,
        },
    ];
    if let Some(error) = bridge_error {
        children.push(error_card(
            "banana.models.bridge_error_card",
            "banana.models.bridge_error",
            format!("Bridge error: {}", truncate_bytes(error, 400)),
            UiTone::Danger,
            8,
            UiElevation::Flat,
        ));
    }
    children.push(build_model_config_scroll(ui));
    let root = UiNode::Scroll {
        id: "banana.models.settings_scroll".into(),
        axis: UiScrollAxis::Vertical,
        grow: true,
        children: vec![UiNode::Column {
            id: "banana.models.settings_col".into(),
            gap: Some(2),
            children,
        }],
    };
    crate::settings_contribution(MODELS_SURFACE_ID, "Models", "models", root)
}

fn provider_display_label(provider: &model_ui::ModelProviderView) -> String {
    if provider.name == "default" {
        match provider.kind.as_str() {
            "openai_chat_completions" => "openai".into(),
            "openai_responses" => "responses".into(),
            "anthropic_messages" => "anthropic".into(),
            "google_gemini" => "gemini".into(),
            other => other.into(),
        }
    } else {
        provider.name.clone()
    }
}

fn build_effort_menu(
    ui: &UiState,
    selection: &model_ui::ModelSelectionView,
    model_id: &str,
) -> UiNode {
    let provider = selection
        .provider
        .as_deref()
        .unwrap_or("default")
        .to_string();
    let effort_selection = model_ui::ModelSelectionView {
        provider: selection.provider.clone(),
        model: Some(model_id.to_string()),
        effort: selection.effort.clone(),
    };
    let levels = model_ui::effort_levels(ui, &effort_selection);
    let mut rows = vec![UiNode::Row {
        id: "banana.model.menu.effort.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Button {
                id: "banana.model.menu.back".into(),
                label: "‹ Models".into(),
                action: "model.menu.back".into(),
                payload: None,
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: true,
            },
            UiNode::Spacer {
                id: "banana.model.menu.effort.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::IconButton {
                id: "banana.model.menu.close".into(),
                icon: UiIcon::Close,
                label: "Close".into(),
                action: "model.menu.close".into(),
                payload: None,
                tone: UiTone::Neutral,
                size: Some(26),
                shape: UiButtonShape::Circle,
                selected: false,
                disabled: false,
            },
        ],
    }];
    rows.push(UiNode::Text {
        id: "banana.model.menu.effort.title".into(),
        text: format!("Reasoning effort for {provider}/{model_id}"),
        style: UiTextStyle::Strong,
    });
    if levels.is_empty() {
        rows.push(UiNode::Text {
            id: "banana.model.menu.effort.empty".into(),
            text: "The model catalog reports no reasoning-effort granularity for this model. No levels are invented.".into(),
            style: UiTextStyle::Small,
        });
        rows.push(UiNode::Button {
            id: "banana.model.menu.effort.default".into(),
            label: "Use model without effort override".into(),
            action: "model.select_effort".into(),
            payload: Some(json!({"effort": ""})),
            tone: UiTone::Info,
            selected: selection.effort.is_none(),
            disabled: false,
            compact: false,
        });
    } else {
        rows.push(UiNode::Text {
            id: "banana.model.menu.effort.label".into(),
            text: "Effort (from discovered model catalog)".into(),
            style: UiTextStyle::Small,
        });
        let mut effort_children = Vec::new();
        for (index, level) in levels.iter().enumerate() {
            effort_children.push(UiNode::Button {
                id: format!("banana.model.menu.effort.{index}"),
                label: level.clone(),
                action: "model.select_effort".into(),
                payload: Some(json!({"effort": level})),
                tone: UiTone::Neutral,
                selected: selection.effort.as_deref() == Some(level.as_str()),
                disabled: false,
                compact: true,
            });
        }
        rows.push(UiNode::Row {
            id: "banana.model.menu.efforts".into(),
            gap: Some(2),
            children: effort_children,
        });
        rows.push(UiNode::Button {
            id: "banana.model.menu.effort.none".into(),
            label: "Use model default effort".into(),
            action: "model.select_effort".into(),
            payload: Some(json!({"effort": ""})),
            tone: UiTone::Neutral,
            selected: selection.effort.is_none(),
            disabled: false,
            compact: true,
        });
    }
    UiNode::Card {
        id: "banana.model.menu".into(),
        title: None,
        subtitle: None,
        tone: None,
        padding: Some(10),
        elevation: UiElevation::Low,
        max_width: None,
        align: None,
        selected: false,
        action: None,
        payload: None,
        children: rows,
    }
}

fn build_model_menu(ui: &UiState, active: &str) -> Option<UiNode> {
    if !ui.model.menu_open {
        return None;
    }
    let selection = model_ui::effective_selection(ui, active);
    if let Some(model_id) = ui.model.menu_effort_model.as_deref() {
        return Some(build_effort_menu(ui, &selection, model_id));
    }
    let mut rows = Vec::new();
    rows.push(UiNode::Row {
        id: "banana.model.menu.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Text {
                id: "banana.model.menu.title".into(),
                text: "Model".into(),
                style: UiTextStyle::Strong,
            },
            UiNode::Spacer {
                id: "banana.model.menu.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Button {
                id: "banana.model.menu.open_settings".into(),
                label: "Models settings".into(),
                action: "shell.settings.open".into(),
                payload: Some(json!({"category": "models"})),
                tone: UiTone::Info,
                selected: false,
                disabled: false,
                compact: true,
            },
            UiNode::Button {
                id: "banana.model.refresh".into(),
                label: "Refresh".into(),
                action: "model.refresh".into(),
                payload: None,
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: true,
            },
            UiNode::IconButton {
                id: "banana.model.menu.close".into(),
                icon: UiIcon::Close,
                label: "Close".into(),
                action: "model.menu.close".into(),
                payload: None,
                tone: UiTone::Neutral,
                size: Some(26),
                shape: UiButtonShape::Circle,
                selected: false,
                disabled: false,
            },
        ],
    });
    if let Some(error) = &ui.model.error {
        rows.push(UiNode::Text {
            id: "banana.model.menu.error".into(),
            text: truncate_bytes(error, 300),
            style: UiTextStyle::Small,
        });
    }
    rows.push(UiNode::TextInput {
        id: "banana.model.menu.search_input".into(),
        label: None,
        placeholder: Some("Search models, providers…".into()),
        value: Some(ui.model.menu_search.clone()),
        action: "model.menu.search".into(),
        change_action: Some("model.menu.search".into()),
        payload: None,
        disabled: false,
        autofocus: true,
        escape_action: None,
        image_paste_action: None,
        live_change: true,
    });
    let query = ui.model.menu_search.trim().to_ascii_lowercase();
    let configured: Vec<&model_ui::ModelProviderView> = ui
        .model
        .providers
        .iter()
        .filter(|provider| model_ui::provider_is_configured(provider))
        .collect();
    let mut groups = Vec::new();
    let mut matches = 0usize;
    for (group_index, provider) in configured.iter().enumerate() {
        let mut models: Vec<(String, Option<String>, Vec<String>, Option<bool>)> = Vec::new();
        if let Some(model) = provider
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            let discovered =
                if ui.model.discovered_provider.as_deref() == Some(provider.name.as_str()) {
                    ui.model.discovered.iter().find(|item| item.id == model)
                } else {
                    None
                };
            models.push((
                model.to_string(),
                discovered.and_then(|item| item.display_name.clone()),
                discovered
                    .map(|item| item.efforts.clone())
                    .unwrap_or_default(),
                discovered.and_then(|item| item.vision),
            ));
        }
        if ui.model.discovered_provider.as_deref() == Some(provider.name.as_str()) {
            for item in &ui.model.discovered {
                if !models.iter().any(|(id, ..)| id == &item.id) {
                    models.push((
                        item.id.clone(),
                        item.display_name.clone(),
                        item.efforts.clone(),
                        item.vision,
                    ));
                }
            }
        }
        let visible: Vec<(String, Option<String>, Vec<String>, Option<bool>)> = models
            .into_iter()
            .filter(|(id, display, _, _)| {
                let haystack =
                    format!("{} {}", id, display.clone().unwrap_or_default()).to_ascii_lowercase();
                query.is_empty() || haystack.contains(&query)
            })
            .collect();
        if visible.is_empty() && !query.is_empty() {
            continue;
        }
        matches += visible.len();
        let mut group_children = vec![UiNode::SectionHeader {
            id: format!("banana.model.menu.group.{group_index}.header"),
            title: provider_display_label(provider),
            icon: Some(UiIcon::Sparkle),
            trailing: Some(format!("{}", visible.len())),
            action: None,
            payload: None,
        }];
        if visible.is_empty() {
            group_children.push(UiNode::Text {
                id: format!("banana.model.menu.group.{group_index}.empty"),
                text: "No catalog models reported for this provider yet. Run Discover models or configure a default model in Models settings.".into(),
                style: UiTextStyle::Small,
            });
        }
        const MODEL_MENU_VISIBLE_LIMIT: usize = 32;
        let shown = visible.len().min(MODEL_MENU_VISIBLE_LIMIT);
        let mut model_cells = Vec::new();
        let mut detail_text: Option<(usize, String)> = None;
        for (model_index, (id, display, efforts, vision)) in visible.iter().take(shown).enumerate()
        {
            let label = display
                .as_deref()
                .filter(|display| !display.trim().is_empty())
                .unwrap_or(id);
            let mut model_row_children = vec![UiNode::Button {
                id: format!("banana.model.menu.group.{group_index}.model.{model_index}"),
                label: truncate_bytes(label, 32),
                action: "model.menu.pick_model".into(),
                payload: Some(json!({"provider": provider.name, "model": id})),
                tone: UiTone::Neutral,
                selected: selection.provider.as_deref() == Some(provider.name.as_str())
                    && selection.model.as_deref() == Some(id.as_str()),
                disabled: false,
                compact: true,
            }];
            model_row_children.push(UiNode::IconButton {
                id: format!("banana.model.menu.group.{group_index}.model.{model_index}.info"),
                icon: UiIcon::Info,
                label: "Model info".into(),
                action: "model.menu.info".into(),
                payload: Some(json!({"provider": provider.name, "model": id})),
                tone: UiTone::Neutral,
                size: Some(22),
                shape: UiButtonShape::Circle,
                selected: ui.model.menu_info_model.as_deref() == Some(id.as_str()),
                disabled: false,
            });
            let mut cell_children = vec![UiNode::Row {
                id: format!("banana.model.menu.group.{group_index}.model.{model_index}.row"),
                gap: Some(1),
                children: model_row_children,
            }];
            let mut tags = Vec::new();
            if !efforts.is_empty() {
                tags.push(UiNode::Badge {
                    id: format!(
                        "banana.model.menu.group.{group_index}.model.{model_index}.effort_tag"
                    ),
                    text: format!("{} efforts", efforts.len()),
                    tone: UiTone::Info,
                });
            }
            match vision {
                Some(true) => tags.push(UiNode::Badge {
                    id: format!(
                        "banana.model.menu.group.{group_index}.model.{model_index}.vision_tag"
                    ),
                    text: "vision".into(),
                    tone: UiTone::Success,
                }),
                Some(false) => tags.push(UiNode::Badge {
                    id: format!(
                        "banana.model.menu.group.{group_index}.model.{model_index}.vision_tag"
                    ),
                    text: "no vision".into(),
                    tone: UiTone::Warning,
                }),
                None => {}
            }
            if !tags.is_empty() {
                cell_children.push(UiNode::Row {
                    id: format!("banana.model.menu.group.{group_index}.model.{model_index}.tags"),
                    gap: Some(1),
                    children: tags,
                });
            }
            model_cells.push(UiNode::Column {
                id: format!("banana.model.menu.group.{group_index}.model.{model_index}.cell"),
                gap: Some(1),
                children: cell_children,
            });
            if ui.model.menu_info_model.as_deref() == Some(id.as_str()) {
                let detail = format!(
                    "Provider {} · source {} · effort levels {} · vision {}",
                    provider.name,
                    if ui.model.discovered_provider.as_deref() == Some(provider.name.as_str()) {
                        "discovered catalog"
                    } else {
                        "configured model"
                    },
                    if efforts.is_empty() {
                        "not reported".to_string()
                    } else {
                        efforts.join(", ")
                    },
                    match vision {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "not reported",
                    }
                );
                detail_text = Some((model_index, detail));
            }
        }
        if !model_cells.is_empty() {
            group_children.push(UiNode::Grid {
                id: format!("banana.model.menu.group.{group_index}.models"),
                columns: 4,
                children: model_cells,
            });
        }
        if visible.len() > shown {
            group_children.push(UiNode::Text {
                id: format!("banana.model.menu.group.{group_index}.more"),
                text: format!(
                    "Showing {shown} of {} models from the discovered catalog — type in search to narrow.",
                    visible.len()
                ),
                style: UiTextStyle::Small,
            });
        }
        if let Some((model_index, detail)) = detail_text {
            group_children.push(UiNode::Text {
                id: format!("banana.model.menu.group.{group_index}.model.{model_index}.info_text"),
                text: truncate_bytes(&detail, 180),
                style: UiTextStyle::Small,
            });
        }
        let mut group_actions = vec![UiNode::Button {
            id: format!("banana.model.menu.group.{group_index}.discover"),
            label: "Discover models".into(),
            action: "model.discover".into(),
            payload: Some(json!({"provider": provider.name})),
            tone: UiTone::Neutral,
            selected: false,
            disabled: false,
            compact: true,
        }];
        if ui.model.discovered_provider.as_deref() == Some(provider.name.as_str()) {
            if let Some(text) = ui
                .model
                .discover_error
                .clone()
                .or_else(|| ui.model.discover_notice.clone())
            {
                group_actions.push(UiNode::Text {
                    id: format!("banana.model.menu.group.{group_index}.discover_status"),
                    text: truncate_bytes(&text, 160),
                    style: UiTextStyle::Small,
                });
            }
        }
        group_children.push(UiNode::Row {
            id: format!("banana.model.menu.group.{group_index}.actions"),
            gap: Some(2),
            children: group_actions,
        });
        groups.push(UiNode::Column {
            id: format!("banana.model.menu.group.{group_index}"),
            gap: Some(1),
            children: group_children,
        });
    }
    if configured.is_empty() {
        rows.push(UiNode::Column {
            id: "banana.model.menu.empty".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.model.menu.empty_text".into(),
                    text: "No real model provider is configured. Open Models settings to add provider, base URL, API key and model.".into(),
                    style: UiTextStyle::Small,
                },
                UiNode::Button {
                    id: "banana.model.menu.empty_settings".into(),
                    label: "Open Models settings".into(),
                    action: "shell.settings.open".into(),
                    payload: Some(json!({"category": "models"})),
                    tone: UiTone::Info,
                    selected: false,
                    disabled: false,
                    compact: true,
                },
            ],
        });
    } else {
        for group in groups {
            rows.push(group);
        }
        if matches == 0 && !query.is_empty() {
            rows.push(UiNode::Text {
                id: "banana.model.menu.no_matches".into(),
                text: format!("No models match \"{}\".", ui.model.menu_search.trim()),
                style: UiTextStyle::Small,
            });
        }
    }
    Some(UiNode::Card {
        id: "banana.model.menu".into(),
        title: None,
        subtitle: None,
        tone: None,
        padding: Some(10),
        elevation: UiElevation::Low,
        max_width: None,
        align: None,
        selected: false,
        action: None,
        payload: None,
        children: rows,
    })
}

fn build_composer_node(ui: &UiState, chat: &ChatState, active: &str) -> UiNode {
    let running = matches!(chat.status.as_str(), "running" | "stopping");
    let (selector_label, selector_detail) = model_ui::selector_parts(ui, active);
    let mut toolbar_children = vec![
        UiNode::IconButton {
            id: "banana.composer.new_chat".into(),
            icon: UiIcon::Plus,
            label: "New chat".into(),
            action: "chat.new".into(),
            payload: None,
            tone: UiTone::Neutral,
            size: Some(30),
            shape: UiButtonShape::Circle,
            selected: false,
            disabled: false,
        },
        UiNode::Spacer {
            id: "banana.composer.spacer".into(),
            size: None,
            grow: true,
        },
    ];
    if running {
        toolbar_children.push(UiNode::Spinner {
            id: "banana.composer.running_spinner".into(),
            size: Some(14),
        });
    }
    toolbar_children.push(UiNode::Select {
        id: "banana.model.selector".into(),
        label: selector_label,
        detail: selector_detail,
        action: "model.menu.toggle".into(),
        payload: None,
        selected: ui.model.menu_open,
        disabled: false,
        max_width: Some(280),
    });
    toolbar_children.push(UiNode::IconButton {
        id: "banana.send".into(),
        icon: if running { UiIcon::Close } else { UiIcon::Send },
        label: if running { "Stop" } else { "Send" }.into(),
        action: if running { "chat.stop" } else { "chat.send" }.into(),
        payload: if running {
            None
        } else {
            Some(json!({"submit": "button"}))
        },
        tone: UiTone::Info,
        size: Some(36),
        shape: UiButtonShape::Circle,
        selected: false,
        disabled: false,
    });
    let mut composer_children = Vec::new();
    if !chat.pending_images.is_empty() {
        let selection = model_ui::effective_selection(ui, active);
        let mut attachment_children = vec![UiNode::Text {
            id: "banana.composer.attachments.label".into(),
            text: format!("Attachments ({})", chat.pending_images.len()),
            style: UiTextStyle::Small,
        }];
        for (index, image) in chat.pending_images.iter().enumerate() {
            let dimensions = match (image.width, image.height) {
                (Some(width), Some(height)) => format!("PNG {width}×{height}"),
                _ => "PNG".to_string(),
            };
            attachment_children.push(UiNode::Column {
                id: format!("banana.composer.attachment.{index}"),
                gap: Some(1),
                children: vec![
                    UiNode::Image {
                        id: format!("banana.composer.attachment.{index}.image"),
                        src: image.data_uri.clone(),
                        alt: Some("Pasted image".into()),
                        fit: UiImageFit::Cover,
                        width: Some(56),
                        height: Some(56),
                        action: None,
                        payload: None,
                    },
                    UiNode::Row {
                        id: format!("banana.composer.attachment.{index}.meta"),
                        gap: Some(1),
                        children: vec![
                            UiNode::Text {
                                id: format!("banana.composer.attachment.{index}.dims"),
                                text: dimensions,
                                style: UiTextStyle::Small,
                            },
                            UiNode::IconButton {
                                id: format!("banana.composer.attachment.{index}.remove"),
                                icon: UiIcon::Close,
                                label: "Remove image".into(),
                                action: "chat.remove_image".into(),
                                payload: Some(json!({"index": index})),
                                tone: UiTone::Neutral,
                                size: Some(20),
                                shape: UiButtonShape::Circle,
                                selected: false,
                                disabled: false,
                            },
                        ],
                    },
                ],
            });
        }
        if model_ui::vision_support(ui, &selection) == Some(false) {
            attachment_children.push(UiNode::Badge {
                id: "banana.composer.vision_warning".into(),
                text: "Selected model has no image input — pick a vision-capable model".into(),
                tone: UiTone::Warning,
            });
        }
        composer_children.push(UiNode::Row {
            id: "banana.composer.attachments".into(),
            gap: Some(2),
            children: attachment_children,
        });
    }
    composer_children.push(UiNode::TextInput {
        id: "banana.input".into(),
        label: None,
        placeholder: Some("问任何问题".into()),
        value: if chat.input_clear_toggle {
            Some(String::new())
        } else {
            None
        },
        action: "chat.send".into(),
        change_action: Some("chat.draft".into()),
        payload: None,
        disabled: false,
        autofocus: true,
        escape_action: None,
        image_paste_action: Some("chat.paste_image".into()),
        live_change: false,
    });
    composer_children.push(UiNode::Toolbar {
        id: "banana.composer.toolbar".into(),
        gap: Some(2),
        children: toolbar_children,
    });
    UiNode::Composer {
        id: "banana.composer".into(),
        model: None,
        hint: None,
        children: composer_children,
    }
}

fn format_latency_ms(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

fn build_metrics_row(chat: &ChatState) -> UiNode {
    let mut children = Vec::new();
    if let Some(stream) = &chat.model_stream {
        if let Some(ttft) = stream.ttft_ms {
            children.push(UiNode::Text {
                id: "banana.model.ttft".into(),
                text: format!("TTFT {}", format_latency_ms(ttft)),
                style: UiTextStyle::Small,
            });
        }
        if let Some(speed) = stream.tokens_per_second {
            if speed > 0.0 {
                children.push(UiNode::Text {
                    id: "banana.model.speed".into(),
                    text: format!("{speed:.0} token/s"),
                    style: UiTextStyle::Small,
                });
            }
        }
        let total = stream.total_tokens.unwrap_or_else(|| {
            stream.usage.total_tokens.unwrap_or_else(|| {
                stream.usage.input_tokens
                    + stream.usage.output_tokens
                    + stream.usage.cache_read_tokens
                    + stream.usage.cache_write_tokens
            })
        });
        if total > 0 {
            children.push(UiNode::Text {
                id: "banana.model.tokens".into(),
                text: format!("{total} tok"),
                style: UiTextStyle::Small,
            });
        }
        if let Some(cache) = stream.cache_hit_percent {
            children.push(UiNode::Text {
                id: "banana.model.cache".into(),
                text: format!("缓存命中 {cache:.0}%"),
                style: UiTextStyle::Small,
            });
        }
    }
    children.push(UiNode::Spacer {
        id: "banana.model.status_line.spacer".into(),
        size: None,
        grow: true,
    });
    children.push(UiNode::Text {
        id: "banana.chat.disclaimer".into(),
        text: "内容由AI生成，重要信息请务必核查".into(),
        style: UiTextStyle::Small,
    });
    UiNode::Row {
        id: "banana.model.status_line".into(),
        gap: Some(2),
        children,
    }
}

pub(super) fn build_chat_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    let active = ui.active_session_id.clone();
    let has_active = !active.is_empty();
    let (workspace_id, _session_name, _preset) = session_info(ui, &active);
    let is_banana_direct = active == BANANA_SINGLETON_SESSION_ID;
    let chat = ui
        .chats
        .get(&active)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let title = if is_banana_direct {
        "Super Banana".to_string()
    } else {
        session_display_name(ui, &active)
    };
    let workspace_label = if is_banana_direct {
        "Super Banana".to_string()
    } else {
        workspace_name(ui, workspace_id.as_deref()).unwrap_or_else(|| "Project workspace".into())
    };
    let subtitle = if is_banana_direct {
        "Direct session · full Clevis control".to_string()
    } else {
        format!("{workspace_label} · Project session")
    };

    let mut children = Vec::new();
    if has_active {
        let header = vec![
            UiNode::Avatar {
                id: "banana.chat.avatar".into(),
                src: None,
                initials: Some(initials_for(&workspace_label)),
                size: Some(32),
                tone: if is_banana_direct {
                    UiTone::Warning
                } else {
                    UiTone::Info
                },
                status: Some(tone_for_chat_status(&chat.status)),
                action: None,
                payload: None,
            },
            UiNode::Column {
                id: "banana.chat.title_col".into(),
                gap: Some(0),
                children: vec![
                    UiNode::Text {
                        id: "banana.chat.title".into(),
                        text: title,
                        style: UiTextStyle::Heading,
                    },
                    UiNode::Text {
                        id: "banana.chat.subtitle".into(),
                        text: subtitle,
                        style: UiTextStyle::Muted,
                    },
                ],
            },
        ];
        children.push(UiNode::Row {
            id: "banana.chat.header".into(),
            gap: Some(3),
            children: header,
        });
        children.push(UiNode::Divider {
            id: "banana.chat.divider.top".into(),
        });
        children.push(UiNode::Row {
            id: "banana.chat.scope_row".into(),
            gap: Some(2),
            children: vec![
                UiNode::Badge {
                    id: "banana.chat.scope".into(),
                    text: if is_banana_direct {
                        "Full Clevis control".into()
                    } else {
                        "UI actions".into()
                    },
                    tone: if is_banana_direct {
                        UiTone::Warning
                    } else {
                        UiTone::Info
                    },
                },
                UiNode::Spacer {
                    id: "banana.chat.scope.spacer".into(),
                    size: None,
                    grow: true,
                },
                UiNode::Text {
                    id: "banana.chat.history_hint".into(),
                    text: message_count_label(chat.messages.len()),
                    style: UiTextStyle::Small,
                },
            ],
        });
        if is_banana_direct && !ui.missing_dependencies.is_empty() {
            let missing = ui.missing_dependencies.join(", ");
            children.push(UiNode::Card {
                id: "banana.chat.dependency_warning".into(),
                title: None,
                subtitle: None,
                tone: Some(UiTone::Danger),
                padding: Some(10),
                elevation: UiElevation::Low,
                max_width: None,
                align: None,
                selected: false,
                action: None,
                payload: None,
                children: vec![UiNode::Row {
                    id: "banana.chat.dependency_warning.row".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Badge {
                            id: "banana.chat.dependency_warning.badge".into(),
                            text: "MISSING DEPENDENCY".into(),
                            tone: UiTone::Danger,
                        },
                        UiNode::Text {
                            id: "banana.chat.dependency_warning.text".into(),
                            text: format!(
                                "Gateway unavailable: missing dependency {missing}; clevis.discover/describe/invoke are disabled until /common/clevis-gateway is active."
                            ),
                            style: UiTextStyle::Small,
                        },
                    ],
                }],
            });
        }
        if let Some(error) = &chat.error {
            children.push(error_card(
                "banana.chat.error_panel",
                "banana.chat.error",
                format!("{}: {}", error.code, truncate_bytes(&error.message, 1800)),
                UiTone::Danger,
                10,
                UiElevation::Low,
            ));
        }
        if !chat.pending_confirmation.is_empty() && chat.status == "awaiting_confirmation" {
            let summary = pending_summary(&chat.pending_confirmation);
            let mut pending_children = vec![UiNode::Row {
                id: "banana.chat.pending_row".into(),
                gap: Some(2),
                children: vec![
                    UiNode::Text {
                        id: "banana.chat.pending".into(),
                        text: format!("Approval needed: {}", truncate_bytes(&summary, 900)),
                        style: UiTextStyle::Small,
                    },
                    UiNode::Spacer {
                        id: "banana.chat.pending.spacer".into(),
                        size: None,
                        grow: true,
                    },
                    UiNode::Button {
                        id: "banana.chat.confirm".into(),
                        label: "Confirm".into(),
                        action: "chat.confirm".into(),
                        payload: None,
                        tone: UiTone::Warning,
                        selected: false,
                        disabled: false,
                        compact: true,
                    },
                    UiNode::Button {
                        id: "banana.chat.cancel".into(),
                        label: "Cancel".into(),
                        action: "chat.cancel".into(),
                        payload: None,
                        tone: UiTone::Neutral,
                        selected: false,
                        disabled: false,
                        compact: true,
                    },
                ],
            }];
            if let Some(pending) = chat.pending_confirmation.first() {
                pending_children.push(UiNode::ToolCallCard {
                    id: "banana.chat.tool_call".into(),
                    name: truncate_bytes(&pending.name, 60),
                    summary: truncate_bytes(&summary, 400),
                    status: UiToolStatus::Pending,
                    duration_ms: None,
                    detail: Some(truncate_bytes(
                        &serde_json::to_string(&pending.arguments).unwrap_or_default(),
                        400,
                    )),
                    action: None,
                    payload: None,
                });
            }
            children.push(UiNode::Card {
                id: "banana.chat.pending_panel".into(),
                title: None,
                subtitle: None,
                tone: Some(UiTone::Warning),
                padding: Some(10),
                elevation: UiElevation::Low,
                max_width: None,
                align: None,
                selected: false,
                action: None,
                payload: None,
                children: pending_children,
            });
        }
        let running = matches!(chat.status.as_str(), "running" | "stopping");
        let mut message_nodes = message_cards(
            &chat.messages,
            "banana.chat.message",
            MAX_UI_MESSAGES,
            520,
            12,
            running,
        );
        if running {
            message_nodes.push(UiNode::Row {
                id: "banana.chat.working".into(),
                gap: Some(2),
                children: vec![
                    UiNode::Spinner {
                        id: "banana.chat.working.spinner".into(),
                        size: Some(14),
                    },
                    UiNode::Text {
                        id: "banana.chat.working.text".into(),
                        text: "Working…".into(),
                        style: UiTextStyle::Small,
                    },
                ],
            });
            if let Some(stream) = &chat.model_stream {
                let has_stream_content = !stream.text.trim().is_empty()
                    || !stream.reasoning.trim().is_empty()
                    || !stream.tool_calls.is_empty();
                if has_stream_content && !stream_already_committed(&chat.messages, stream) {
                    message_nodes.push(streaming_bubble_card(
                        "banana.chat.streaming",
                        stream,
                        &chat.messages,
                        12,
                    ));
                }
            }
        }
        if message_nodes.is_empty() {
            message_nodes.push(UiNode::EmptyState {
                id: "banana.chat.empty".into(),
                icon: Some(UiIcon::Chat),
                title: "Start a conversation".into(),
                description: Some(
                    if is_banana_direct {
                        "Ask Super Banana to operate Clevis across projects, services and settings. It has full Clevis control in this direct session."
                    } else {
                        "Ask for a change in this project session. Super Banana is available from the Banana chat entry in the sidebar."
                    }
                    .into(),
                ),
                action_label: None,
                action: None,
                payload: None,
            });
        }
        children.push(UiNode::Scroll {
            id: "banana.messages".into(),
            axis: UiScrollAxis::Vertical,
            grow: true,
            children: vec![UiNode::Column {
                id: "banana.messages.col".into(),
                gap: Some(2),
                children: message_nodes,
            }],
        });
        let (status_icon, status_tone) = status_icon_and_tone(&chat.status);
        let status_text = if chat.status == "completed" {
            match chat.last_run_ms {
                Some(ms) => worked_for_label(ms),
                None => "Completed".into(),
            }
        } else {
            display_status(&chat.status).to_string()
        };
        children.push(UiNode::Row {
            id: "banana.chat.status_line".into(),
            gap: Some(2),
            children: vec![
                if matches!(chat.status.as_str(), "running" | "stopping") {
                    UiNode::Spinner {
                        id: "banana.chat.status_spinner".into(),
                        size: Some(12),
                    }
                } else {
                    UiNode::Icon {
                        id: "banana.chat.status_icon".into(),
                        icon: status_icon,
                        size: Some(13),
                        tone: status_tone,
                        action: None,
                        payload: None,
                    }
                },
                UiNode::Text {
                    id: "banana.chat.status_text".into(),
                    text: status_text,
                    style: UiTextStyle::Small,
                },
            ],
        });
        if let Some(menu) = build_model_menu(ui, &active) {
            children.push(menu);
        }
        children.push(build_composer_node(ui, &chat, &active));
        children.push(build_metrics_row(&chat));
    } else {
        children.push(UiNode::Row {
            id: "banana.chat.header".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.chat.title".into(),
                    text: "Project sessions".into(),
                    style: UiTextStyle::Heading,
                },
                UiNode::Spacer {
                    id: "banana.chat.header.spacer".into(),
                    size: None,
                    grow: true,
                },
                UiNode::Badge {
                    id: "banana.chat.status".into(),
                    text: "no session".into(),
                    tone: UiTone::Neutral,
                },
            ],
        });
        children.push(UiNode::Divider {
            id: "banana.chat.divider.top".into(),
        });
        children.push(UiNode::EmptyState {
            id: "banana.chat.no_session".into(),
            icon: Some(UiIcon::FolderOpen),
            title: "No project session selected".into(),
            description: Some(
                "Choose a project session in the sidebar or create a new chat. Super Banana is available from the Banana chat entry in the sidebar at any time."
                    .into(),
            ),
            action_label: None,
            action: None,
            payload: None,
        });
        children.push(UiNode::Spacer {
            id: "banana.chat.empty_spacer".into(),
            size: None,
            grow: true,
        });
    }
    if let Some(error) = bridge_error {
        children.push(UiNode::Text {
            id: "banana.bridge_error".into(),
            text: format!("Bridge error: {}", truncate_bytes(error, 500)),
            style: UiTextStyle::Small,
        });
    }
    // The message scroll owns the remaining height, which pins the composer to
    // the very bottom of the main area.
    let root = UiNode::Pane {
        id: "banana.home.root".into(),
        padding: Some(16),
        padding_bottom: Some(20),
        gap: Some(2),
        grow: true,
        children,
    };
    home_contribution(
        HOME_SURFACE_ID,
        "Banana Chat",
        UiSlot::Center,
        10,
        UiChrome::Bleed,
        root,
    )
}

pub(super) fn build_agent_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    let banana_chat = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let banana_overlay = UiNode::Overlay {
        id: "banana.agent.entry".into(),
        x: Some(96),
        y: Some(10),
        width: 120,
        height: 102,
        anchor: UiAnchor::BottomLeft,
        z: 50,
        scale: None,
        opacity: None,
        action: Some("session.banana".into()),
        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
        animation: Some(UiAnimation {
            duration_ms: 260,
            easing: UiEasing::EaseOut,
        }),
        motion: None,
        follow: None,
        dismiss_action: None,
        children: vec![
            UiNode::Svg {
                id: "banana.agent.art".into(),
                src: banana_svg_uri().into(),
                alt: Some("Super Banana agent".into()),
                fit: UiImageFit::Contain,
                width: Some(78),
                height: Some(78),
                action: None,
                payload: None,
            },
            UiNode::Text {
                id: "banana.agent.label".into(),
                text: "Super Banana".into(),
                style: UiTextStyle::Small,
            },
        ],
    };
    let mut children = vec![banana_overlay];
    if ui.agent_expanded {
        let status = display_status(&banana_chat.status);
        let overlay_running = matches!(banana_chat.status.as_str(), "running" | "stopping");
        let mut message_nodes = message_cards(
            &banana_chat.messages,
            "banana.agent.message",
            AGENT_OVERLAY_MESSAGES,
            280,
            10,
            overlay_running,
        );
        if overlay_running {
            message_nodes.push(UiNode::Row {
                id: "banana.agent.working".into(),
                gap: Some(2),
                children: vec![
                    UiNode::Spinner {
                        id: "banana.agent.working.spinner".into(),
                        size: Some(12),
                    },
                    UiNode::Text {
                        id: "banana.agent.working.text".into(),
                        text: "Working…".into(),
                        style: UiTextStyle::Small,
                    },
                ],
            });
            if let Some(stream) = &banana_chat.model_stream {
                let has_stream_content = !stream.text.trim().is_empty()
                    || !stream.reasoning.trim().is_empty()
                    || !stream.tool_calls.is_empty();
                if has_stream_content && !stream_already_committed(&banana_chat.messages, stream) {
                    message_nodes.push(streaming_bubble_card(
                        "banana.agent.streaming",
                        stream,
                        &banana_chat.messages,
                        10,
                    ));
                }
            }
        }
        if message_nodes.is_empty() {
            message_nodes.push(UiNode::EmptyState {
                id: "banana.agent.empty".into(),
                icon: Some(UiIcon::Sparkle),
                title: "Ask Super Banana".into(),
                description: Some("Inspect, operate or control Clevis from here.".into()),
                action_label: None,
                action: None,
                payload: None,
            });
        }
        let mut panel_children = vec![
            UiNode::Row {
                id: "banana.agent.header".into(),
                gap: Some(2),
                children: vec![
                    UiNode::Image {
                        id: "banana.agent.avatar".into(),
                        src: banana_png_uri().into(),
                        alt: Some("Super Banana agent".into()),
                        fit: UiImageFit::Contain,
                        width: Some(28),
                        height: Some(28),
                        action: None,
                        payload: None,
                    },
                    UiNode::Column {
                        id: "banana.agent.header_text".into(),
                        gap: Some(0),
                        children: vec![
                            UiNode::Text {
                                id: "banana.agent.title".into(),
                                text: "Super Banana".into(),
                                style: UiTextStyle::Strong,
                            },
                            UiNode::Text {
                                id: "banana.agent.subtitle".into(),
                                text: "Super agent · banana-singleton".into(),
                                style: UiTextStyle::Small,
                            },
                        ],
                    },
                    UiNode::Spacer {
                        id: "banana.agent.header.spacer".into(),
                        size: None,
                        grow: true,
                    },
                    UiNode::Badge {
                        id: "banana.agent.status".into(),
                        text: status.into(),
                        tone: tone_for_chat_status(&banana_chat.status),
                    },
                    UiNode::IconButton {
                        id: "banana.agent.close".into(),
                        icon: UiIcon::Close,
                        label: "Close".into(),
                        action: "agent.collapse".into(),
                        payload: None,
                        tone: UiTone::Neutral,
                        size: Some(26),
                        shape: UiButtonShape::Rounded,
                        selected: false,
                        disabled: false,
                    },
                ],
            },
            UiNode::Divider {
                id: "banana.agent.divider.top".into(),
            },
            UiNode::Scroll {
                id: "banana.agent.messages".into(),
                axis: UiScrollAxis::Vertical,
                grow: true,
                children: vec![UiNode::Column {
                    id: "banana.agent.messages.col".into(),
                    gap: Some(1),
                    children: message_nodes,
                }],
            },
        ];
        if !banana_chat.pending_confirmation.is_empty()
            && banana_chat.status == "awaiting_confirmation"
        {
            let summary = pending_summary(&banana_chat.pending_confirmation);
            let mut pending_children = vec![UiNode::Text {
                id: "banana.agent.pending".into(),
                text: format!("Approval needed: {}", truncate_bytes(&summary, 260)),
                style: UiTextStyle::Small,
            }];
            if let Some(pending) = banana_chat.pending_confirmation.first() {
                pending_children.push(UiNode::ToolCallCard {
                    id: "banana.agent.tool_call".into(),
                    name: truncate_bytes(&pending.name, 60),
                    summary: truncate_bytes(&summary, 200),
                    status: UiToolStatus::Pending,
                    duration_ms: None,
                    detail: None,
                    action: None,
                    payload: None,
                });
            }
            pending_children.push(UiNode::Row {
                id: "banana.agent.pending.actions".into(),
                gap: Some(1),
                children: vec![
                    UiNode::Button {
                        id: "banana.agent.confirm".into(),
                        label: "Confirm".into(),
                        action: "agent.confirm".into(),
                        payload: None,
                        tone: UiTone::Warning,
                        selected: false,
                        disabled: false,
                        compact: true,
                    },
                    UiNode::Button {
                        id: "banana.agent.cancel".into(),
                        label: "Cancel".into(),
                        action: "agent.cancel".into(),
                        payload: None,
                        tone: UiTone::Neutral,
                        selected: false,
                        disabled: false,
                        compact: true,
                    },
                ],
            });
            panel_children.push(UiNode::Card {
                id: "banana.agent.pending_panel".into(),
                title: None,
                subtitle: None,
                tone: Some(UiTone::Warning),
                padding: Some(8),
                elevation: UiElevation::Low,
                max_width: None,
                align: None,
                selected: false,
                action: None,
                payload: None,
                children: vec![UiNode::Column {
                    id: "banana.agent.pending.body".into(),
                    gap: Some(1),
                    children: pending_children,
                }],
            });
        }
        if let Some(error) = &banana_chat.error {
            let text = if error.code == "CONFIRMATION_REQUIRED" {
                "Waiting for your approval before continuing.".to_string()
            } else if error.code == "CANCELLED" {
                "Stopped the pending action.".to_string()
            } else {
                truncate_bytes(&error.message, 240)
            };
            panel_children.push(error_card(
                "banana.agent.error_panel",
                "banana.agent.error",
                text,
                if error.code == "CONFIRMATION_REQUIRED" {
                    UiTone::Warning
                } else {
                    UiTone::Danger
                },
                8,
                UiElevation::Low,
            ));
        }
        if let Some(error) = bridge_error {
            panel_children.push(UiNode::Text {
                id: "banana.agent.bridge_error".into(),
                text: format!("Bridge error: {}", truncate_bytes(error, 300)),
                style: UiTextStyle::Small,
            });
        }
        panel_children.push(UiNode::Divider {
            id: "banana.agent.divider.bottom".into(),
        });
        panel_children.push(UiNode::Composer {
            id: "banana.agent.composer".into(),
            model: Some("Super Banana".into()),
            hint: Some("Enter to send · Esc to close".into()),
            children: vec![
                UiNode::TextInput {
                    id: "banana.agent.input".into(),
                    label: None,
                    placeholder: Some("Message Super Banana…".into()),
                    value: if banana_chat.input_clear_toggle {
                        Some(String::new())
                    } else {
                        None
                    },
                    action: "agent.send".into(),
                    change_action: Some("agent.draft".into()),
                    payload: None,
                    disabled: false,
                    autofocus: true,
                    escape_action: Some("agent.collapse".into()),
                    image_paste_action: None,
                    live_change: false,
                },
                UiNode::Toolbar {
                    id: "banana.agent.composer.toolbar".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Icon {
                            id: "banana.agent.composer.attach".into(),
                            icon: UiIcon::Paperclip,
                            size: Some(15),
                            tone: UiTone::Neutral,
                            action: None,
                            payload: None,
                        },
                        UiNode::Spacer {
                            id: "banana.agent.composer.spacer".into(),
                            size: None,
                            grow: true,
                        },
                        UiNode::IconButton {
                            id: "banana.agent.send".into(),
                            icon: UiIcon::Send,
                            label: "Send".into(),
                            action: "agent.send".into(),
                            payload: Some(json!({"submit": "button"})),
                            tone: UiTone::Info,
                            size: Some(32),
                            shape: UiButtonShape::Circle,
                            selected: false,
                            disabled: false,
                        },
                    ],
                },
            ],
        });
        let chat_panel = UiNode::Panel {
            id: "banana.agent.chat.panel".into(),
            title: None,
            tone: None,
            grow: true,
            padding: Some(12),
            max_width: None,
            align: None,
            elevated: true,
            children: panel_children,
        };
        children.push(UiNode::Overlay {
            id: "banana.agent.chat".into(),
            x: Some(0),
            y: Some(0),
            width: 380,
            height: 392,
            anchor: UiAnchor::TopLeft,
            z: 60,
            scale: None,
            opacity: None,
            action: None,
            payload: None,
            animation: Some(UiAnimation {
                duration_ms: 220,
                easing: UiEasing::EaseOut,
            }),
            motion: None,
            follow: Some("banana.agent.entry".into()),
            dismiss_action: Some("agent.collapse".into()),
            children: vec![chat_panel],
        });
    }
    let root = UiNode::Column {
        id: "banana.agent.root".into(),
        gap: Some(0),
        children,
    };
    home_contribution(
        AGENT_SURFACE_ID,
        "Super Banana",
        UiSlot::Center,
        99,
        UiChrome::Plain,
        root,
    )
}
