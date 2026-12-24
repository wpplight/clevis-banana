use super::*;
use clevis_ui::{
    UiAlign, UiAnchor, UiAnimation, UiButtonShape, UiContribution, UiEasing, UiElevation, UiIcon,
    UiImageFit, UiNode, UiScrollAxis, UiSlot, UiTab, UiTextStyle, UiTone, UiToolStatus,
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
        "running" | "ready" => (UiIcon::Clock, UiTone::Info),
        "awaiting_confirmation" => (UiIcon::Alert, UiTone::Warning),
        "denied" | "error" | "cancelled" | "timeout" | "max_steps" => {
            (UiIcon::Alert, UiTone::Danger)
        }
        _ => (UiIcon::Info, UiTone::Neutral),
    }
}

fn bubble_card(id: &str, text: &str, role: &str, max_width: u16, padding: u8) -> UiNode {
    let is_user = role == "user";
    UiNode::Card {
        id: id.into(),
        title: None,
        subtitle: None,
        tone: if is_user { None } else { Some(UiTone::Info) },
        padding: Some(padding),
        elevation: if is_user {
            UiElevation::Low
        } else {
            UiElevation::Flat
        },
        max_width: Some(max_width),
        align: Some(if is_user {
            UiAlign::End
        } else {
            UiAlign::Start
        }),
        selected: false,
        action: None,
        payload: None,
        children: vec![UiNode::Text {
            id: format!("{id}.text"),
            text: truncate_bytes(text, MAX_UI_MESSAGE_BYTES),
            style: UiTextStyle::Body,
        }],
    }
}

fn message_cards(
    messages: &[ChatMessageView],
    prefix: &str,
    limit: usize,
    max_width: u16,
    padding: u8,
) -> Vec<UiNode> {
    let skip = messages.len().saturating_sub(limit);
    messages
        .iter()
        .skip(skip)
        .enumerate()
        .map(|(index, message)| {
            bubble_card(
                &format!("{prefix}.{}", index + 1),
                &message.text,
                &message.role,
                max_width,
                padding,
            )
        })
        .collect()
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
        title: "Floating chat".into(),
        subtitle: Some("Full Clevis control".into()),
        badge: Some(truncate_bytes(display_status(&banana_status), 24)),
        badge_tone: tone_for_chat_status(&banana_status),
        icon: Some(UiIcon::Sparkle),
        action: "session.banana".into(),
        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
        selected: ui.agent_expanded,
        disabled: false,
        depth: None,
    });
    children.push(UiNode::Divider {
        id: "banana.sidebar.divider.top".into(),
    });
    // Projects/sessions scroll inside the sidebar; header, settings and the
    // footer stay pinned so the last list row is always scrollable into view.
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
            children.push(UiNode::Text {
                id: format!("banana.sidebar.ws.{workspace_index}.path"),
                text: truncate_bytes(&workspace.dir_path, 120),
                style: UiTextStyle::Small,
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
    children.push(UiNode::ListRow {
        id: "banana.sidebar.settings".into(),
        title: "Settings".into(),
        subtitle: Some("Appearance, grants and plugins".into()),
        icon: Some(UiIcon::Gear),
        trailing: None,
        trailing_tone: UiTone::Neutral,
        status: None,
        action: "shell.settings.open".into(),
        payload: None,
        selected: false,
        disabled: false,
        depth: None,
    });
    children.push(UiNode::Text {
        id: "banana.sidebar.footer".into(),
        text: "Drag the banana to move it. Click to chat; Esc closes.".into(),
        style: UiTextStyle::Small,
    });
    let root = UiNode::Panel {
        id: "banana.sidebar.root".into(),
        title: None,
        tone: None,
        grow: true,
        padding: Some(12),
        max_width: None,
        align: None,
        elevated: false,
        // A growing pane lets the list scroll shrink while the pinned footer
        // keeps a bottom keep-out clear of the window-root Settings orb
        // (48px orb at left 20 / bottom 20 -> 68px zone; canvas adds 72px).
        children: vec![UiNode::Pane {
            id: "banana.sidebar.body".into(),
            padding: None,
            padding_bottom: Some(40),
            gap: Some(2),
            grow: true,
            children,
        }],
    };
    home_contribution(
        SIDEBAR_SURFACE_ID,
        "Banana Workspace",
        UiSlot::Left,
        10,
        root,
    )
}

pub(super) fn build_chat_contribution(ui: &UiState, bridge_error: Option<&str>) -> UiContribution {
    let active = ui.active_session_id.clone();
    let has_active = !active.is_empty();
    let (workspace_id, _session_name, _preset) = session_info(ui, &active);
    let chat = ui
        .chats
        .get(&active)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let title = session_display_name(ui, &active);
    let workspace_label =
        workspace_name(ui, workspace_id.as_deref()).unwrap_or_else(|| "Project workspace".into());

    let mut children = Vec::new();
    if has_active {
        let mut header = vec![
            UiNode::Avatar {
                id: "banana.chat.avatar".into(),
                src: None,
                initials: Some(initials_for(&workspace_label)),
                size: Some(32),
                tone: UiTone::Info,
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
                        text: format!("{workspace_label} · Project session"),
                        style: UiTextStyle::Muted,
                    },
                ],
            },
            UiNode::Spacer {
                id: "banana.chat.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Badge {
                id: "banana.chat.preset".into(),
                text: "normal".into(),
                tone: UiTone::Neutral,
            },
            UiNode::Badge {
                id: "banana.chat.status".into(),
                text: truncate_bytes(display_status(&chat.status), 60),
                tone: tone_for_chat_status(&chat.status),
            },
        ];
        if let Some(workspace_id) = &workspace_id {
            header.push(UiNode::IconButton {
                id: "banana.chat.new_session".into(),
                icon: UiIcon::Plus,
                label: "New chat".into(),
                action: "session.new".into(),
                payload: Some(json!({"workspace_id": workspace_id})),
                tone: UiTone::Neutral,
                size: Some(28),
                shape: UiButtonShape::Rounded,
                selected: false,
                disabled: false,
            });
        }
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
                    text: "UI actions".into(),
                    tone: UiTone::Info,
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
        let mut message_nodes = message_cards(
            &chat.messages,
            "banana.chat.message",
            MAX_UI_MESSAGES,
            520,
            12,
        );
        if message_nodes.is_empty() {
            message_nodes.push(UiNode::EmptyState {
                id: "banana.chat.empty".into(),
                icon: Some(UiIcon::Chat),
                title: "Start a conversation".into(),
                description: Some(
                    "Ask for a change in this project session. Super Banana is always available from the floating banana."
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
                if chat.status == "running" {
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
        children.push(UiNode::Composer {
            id: "banana.composer".into(),
            model: Some("Clevis agent".into()),
            hint: Some("Enter to send".into()),
            children: vec![
                UiNode::TextInput {
                    id: "banana.input".into(),
                    label: None,
                    placeholder: Some("Ask for a follow-up change…".into()),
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
                },
                UiNode::Toolbar {
                    id: "banana.composer.toolbar".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Icon {
                            id: "banana.composer.attach".into(),
                            icon: UiIcon::Paperclip,
                            size: Some(16),
                            tone: UiTone::Neutral,
                            action: None,
                            payload: None,
                        },
                        UiNode::Icon {
                            id: "banana.composer.plus".into(),
                            icon: UiIcon::Plus,
                            size: Some(16),
                            tone: UiTone::Neutral,
                            action: None,
                            payload: None,
                        },
                        UiNode::Spacer {
                            id: "banana.composer.spacer".into(),
                            size: None,
                            grow: true,
                        },
                        UiNode::IconButton {
                            id: "banana.send".into(),
                            icon: UiIcon::Send,
                            label: "Send".into(),
                            action: "chat.send".into(),
                            payload: Some(json!({"submit": "button"})),
                            tone: UiTone::Info,
                            size: Some(34),
                            shape: UiButtonShape::Circle,
                            selected: false,
                            disabled: false,
                        },
                    ],
                },
            ],
        });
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
                "Choose a project session in the sidebar or create a new chat. Super Banana is available from the floating banana at any time."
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
    let root = UiNode::Panel {
        id: "banana.home.root".into(),
        title: None,
        tone: None,
        grow: true,
        padding: Some(16),
        max_width: None,
        align: None,
        elevated: false,
        children: vec![UiNode::Column {
            id: "banana.body".into(),
            gap: Some(2),
            children,
        }],
    };
    home_contribution(HOME_SURFACE_ID, "Banana Chat", UiSlot::Center, 10, root)
}

pub(super) fn build_context_contribution(
    ui: &UiState,
    state_status: &Value,
    bridge_error: Option<&str>,
) -> UiContribution {
    let active = ui.active_session_id.clone();
    let has_active = !active.is_empty();
    let (workspace_id, _session_name, _preset) = session_info(ui, &active);
    let chat = ui
        .chats
        .get(&active)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let banana_chat = ui
        .chats
        .get(BANANA_SINGLETON_SESSION_ID)
        .cloned()
        .unwrap_or_else(ChatState::default);
    let state = state_kind(state_status);
    let thought = string_field(state_status, "thought").unwrap_or_default();
    let workspace_label = workspace_name(ui, workspace_id.as_deref())
        .or_else(|| workspace_id.clone())
        .unwrap_or_else(|| "—".into());
    let selected_tab = match ui.context_tab.as_str() {
        "context" => "context",
        "tools" => "tools",
        _ => "session",
    };

    let mut children = vec![UiNode::Row {
        id: "banana.context.header".into(),
        gap: Some(2),
        children: vec![
            UiNode::Text {
                id: "banana.context.title".into(),
                text: "Context".into(),
                style: UiTextStyle::Heading,
            },
            UiNode::Spacer {
                id: "banana.context.header.spacer".into(),
                size: None,
                grow: true,
            },
            UiNode::Badge {
                id: "banana.context.agent_state".into(),
                text: truncate_bytes(&state, 40),
                tone: tone_for_banana_state(&state),
            },
        ],
    }];
    children.push(UiNode::Divider {
        id: "banana.context.divider.top".into(),
    });
    children.push(UiNode::Tabs {
        id: "banana.context.tabs".into(),
        tabs: vec![
            UiTab {
                id: "banana.context.tab.session".into(),
                label: "Session".into(),
                icon: Some(UiIcon::Chat),
                action: "context.tab".into(),
                payload: Some(json!({"tab": "session"})),
                selected: selected_tab == "session",
                badge: None,
                badge_tone: UiTone::Neutral,
            },
            UiTab {
                id: "banana.context.tab.context".into(),
                label: "Context".into(),
                icon: Some(UiIcon::File),
                action: "context.tab".into(),
                payload: Some(json!({"tab": "context"})),
                selected: selected_tab == "context",
                badge: None,
                badge_tone: UiTone::Neutral,
            },
            UiTab {
                id: "banana.context.tab.tools".into(),
                label: "Tools".into(),
                icon: Some(UiIcon::Terminal),
                action: "context.tab".into(),
                payload: Some(json!({"tab": "tools"})),
                selected: selected_tab == "tools",
                badge: None,
                badge_tone: UiTone::Neutral,
            },
        ],
    });
    match selected_tab {
        "session" => {
            if has_active {
                children.push(UiNode::Card {
                    id: "banana.context.session.panel".into(),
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
                    children: vec![UiNode::Column {
                        id: "banana.context.session.panel.body".into(),
                        gap: Some(1),
                        children: vec![
                            UiNode::SectionHeader {
                                id: "banana.context.session.label".into(),
                                title: "Current session".into(),
                                icon: Some(UiIcon::Chat),
                                trailing: None,
                                action: None,
                                payload: None,
                            },
                            UiNode::Text {
                                id: "banana.context.session".into(),
                                text: session_display_name(ui, &active),
                                style: UiTextStyle::Strong,
                            },
                            UiNode::Text {
                                id: "banana.context.session_id".into(),
                                text: truncate_bytes(&active, 120),
                                style: UiTextStyle::Small,
                            },
                            UiNode::Text {
                                id: "banana.context.workspace".into(),
                                text: format!("Workspace · {workspace_label}"),
                                style: UiTextStyle::Small,
                            },
                            UiNode::Row {
                                id: "banana.context.session.badges".into(),
                                gap: Some(1),
                                children: vec![
                                    UiNode::Badge {
                                        id: "banana.context.preset".into(),
                                        text: "normal".into(),
                                        tone: UiTone::Neutral,
                                    },
                                    UiNode::Badge {
                                        id: "banana.context.status".into(),
                                        text: truncate_bytes(display_status(&chat.status), 40),
                                        tone: tone_for_chat_status(&chat.status),
                                    },
                                ],
                            },
                            UiNode::SectionHeader {
                                id: "banana.context.tools_label".into(),
                                title: "Capabilities".into(),
                                icon: Some(UiIcon::Terminal),
                                trailing: None,
                                action: None,
                                payload: None,
                            },
                            UiNode::Badge {
                                id: "banana.context.tools".into(),
                                text: "UI actions".into(),
                                tone: UiTone::Info,
                            },
                            UiNode::Text {
                                id: "banana.context.tools_scope".into(),
                                text: "List, click, type, scroll, drag and screenshot actions on the Clevis UI. Gateway tools are exclusive to Super Banana."
                                    .into(),
                                style: UiTextStyle::Small,
                            },
                            UiNode::SectionHeader {
                                id: "banana.context.history_label".into(),
                                title: "History".into(),
                                icon: Some(UiIcon::Clock),
                                trailing: None,
                                action: None,
                                payload: None,
                            },
                            UiNode::Text {
                                id: "banana.context.history".into(),
                                text: format!(
                                    "/agent/context · {}",
                                    message_count_label(chat.messages.len())
                                ),
                                style: UiTextStyle::Small,
                            },
                        ],
                    }],
                });
            } else {
                children.push(UiNode::Text {
                    id: "banana.context.no_session".into(),
                    text: "Select or create a project session to see its context here.".into(),
                    style: UiTextStyle::Muted,
                });
            }
        }
        "context" => {
            let position_x = state_status
                .get("position")
                .and_then(|position| position.get("x"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let position_y = state_status
                .get("position")
                .and_then(|position| position.get("y"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            children.push(UiNode::Card {
                id: "banana.context.details.panel".into(),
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
                children: vec![UiNode::Column {
                    id: "banana.context.details.body".into(),
                    gap: Some(1),
                    children: vec![
                        UiNode::SectionHeader {
                            id: "banana.context.runtime_label".into(),
                            title: "Runtime".into(),
                            icon: Some(UiIcon::Clock),
                            trailing: None,
                            action: None,
                            payload: None,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.runtime_state".into(),
                            label: "Agent state".into(),
                            value: truncate_bytes(&state, 80),
                            tone: tone_for_banana_state(&state),
                        },
                        UiNode::KeyValue {
                            id: "banana.context.runtime_position".into(),
                            label: "Banana position".into(),
                            value: format!("x {position_x:.0} · y {position_y:.0}"),
                            tone: UiTone::Neutral,
                        },
                        UiNode::SectionHeader {
                            id: "banana.context.thought_label".into(),
                            title: "Latest thought".into(),
                            icon: Some(UiIcon::Sparkle),
                            trailing: None,
                            action: None,
                            payload: None,
                        },
                        UiNode::Text {
                            id: "banana.context.thought".into(),
                            text: if thought.trim().is_empty() {
                                "No active thought".into()
                            } else {
                                truncate_bytes(&thought, 300)
                            },
                            style: UiTextStyle::Small,
                        },
                    ],
                }],
            });
        }
        _ => {
            children.push(UiNode::Card {
                id: "banana.context.tools.panel".into(),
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
                children: vec![UiNode::Column {
                    id: "banana.context.tools.body".into(),
                    gap: Some(1),
                    children: vec![
                        UiNode::SectionHeader {
                            id: "banana.context.tools.section".into(),
                            title: "UI actions".into(),
                            icon: Some(UiIcon::Terminal),
                            trailing: Some("normal preset".into()),
                            action: None,
                            payload: None,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.tool.list".into(),
                            label: "list".into(),
                            value: "Enumerate interactive elements in the current window.".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.tool.click".into(),
                            label: "click".into(),
                            value: "Activate a button, row, tab or overlay.".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.tool.type".into(),
                            label: "type".into(),
                            value: "Enter text into a focused input.".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.tool.scroll".into(),
                            label: "scroll".into(),
                            value: "Scroll a surface by a delta.".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.tool.drag".into(),
                            label: "drag".into(),
                            value: "Move an overlay within the window.".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::KeyValue {
                            id: "banana.context.tool.screenshot".into(),
                            label: "screenshot".into(),
                            value: "Capture the rendered window.".into(),
                            tone: UiTone::Neutral,
                        },
                        UiNode::Text {
                            id: "banana.context.tools.gateway".into(),
                            text: "Gateway tools (clevis.*) are exclusive to Super Banana.".into(),
                            style: UiTextStyle::Small,
                        },
                    ],
                }],
            });
        }
    }
    if has_active {
        if !chat.pending_confirmation.is_empty() {
            let summary = pending_summary(&chat.pending_confirmation);
            let mut pending_children = vec![UiNode::Text {
                id: "banana.context.pending".into(),
                text: format!("Approval needed: {}", truncate_bytes(&summary, 500)),
                style: UiTextStyle::Small,
            }];
            if let Some(pending) = chat.pending_confirmation.first() {
                pending_children.push(UiNode::ToolCallCard {
                    id: "banana.context.tool_call".into(),
                    name: truncate_bytes(&pending.name, 60),
                    summary: truncate_bytes(&summary, 400),
                    status: UiToolStatus::Pending,
                    duration_ms: None,
                    detail: None,
                    action: None,
                    payload: None,
                });
            }
            children.push(UiNode::Card {
                id: "banana.context.pending_panel".into(),
                title: None,
                subtitle: None,
                tone: Some(UiTone::Warning),
                padding: Some(10),
                elevation: UiElevation::Flat,
                max_width: None,
                align: None,
                selected: false,
                action: None,
                payload: None,
                children: pending_children,
            });
        }
        if let Some(error) = &chat.error {
            children.push(error_card(
                "banana.context.error_panel",
                "banana.context.error",
                format!("{}: {}", error.code, truncate_bytes(&error.message, 500)),
                UiTone::Danger,
                10,
                UiElevation::Flat,
            ));
        }
    }
    children.push(UiNode::Divider {
        id: "banana.context.divider.agent".into(),
    });
    children.push(UiNode::Card {
        id: "banana.context.banana.panel".into(),
        title: None,
        subtitle: None,
        tone: Some(UiTone::Info),
        padding: Some(12),
        elevation: UiElevation::Low,
        max_width: None,
        align: None,
        selected: false,
        action: None,
        payload: None,
        children: vec![UiNode::Column {
            id: "banana.context.banana.body".into(),
            gap: Some(1),
            children: vec![
                UiNode::Row {
                    id: "banana.context.banana.header".into(),
                    gap: Some(2),
                    children: vec![
                        UiNode::Text {
                            id: "banana.context.banana.title".into(),
                            text: "Super Banana".into(),
                            style: UiTextStyle::Strong,
                        },
                        UiNode::Spacer {
                            id: "banana.context.banana.spacer".into(),
                            size: None,
                            grow: true,
                        },
                        UiNode::Badge {
                            id: "banana.context.banana.status".into(),
                            text: truncate_bytes(display_status(&banana_chat.status), 40),
                            tone: tone_for_chat_status(&banana_chat.status),
                        },
                    ],
                },
                UiNode::Text {
                    id: "banana.context.banana.hint".into(),
                    text: "Floating super agent in this window. Drag the banana anywhere; click it to chat."
                        .into(),
                    style: UiTextStyle::Small,
                },
                UiNode::Row {
                    id: "banana.context.banana.actions".into(),
                    gap: Some(1),
                    children: vec![UiNode::Button {
                        id: "banana.context.banana.open".into(),
                        label: if ui.agent_expanded {
                            "Close chat".into()
                        } else {
                            "Open chat".into()
                        },
                        action: if ui.agent_expanded {
                            "agent.collapse".into()
                        } else {
                            "agent.open".into()
                        },
                        payload: Some(json!({"session_id": BANANA_SINGLETON_SESSION_ID})),
                        tone: UiTone::Info,
                        selected: false,
                        disabled: false,
                        compact: true,
                    }],
                },
            ],
        }],
    });
    if let Some(error) = state_status
        .get("last_error")
        .and_then(Value::as_str)
        .filter(|error| !error.trim().is_empty())
    {
        children.push(UiNode::Text {
            id: "banana.context.state_error".into(),
            text: format!("Runtime event error: {}", truncate_bytes(error, 400)),
            style: UiTextStyle::Small,
        });
    }
    if let Some(error) = bridge_error {
        children.push(UiNode::Text {
            id: "banana.context.bridge_error".into(),
            text: format!("Bridge error: {}", truncate_bytes(error, 400)),
            style: UiTextStyle::Small,
        });
    }
    children.push(UiNode::Spacer {
        id: "banana.context.spacer".into(),
        size: None,
        grow: true,
    });
    children.push(UiNode::Text {
        id: "banana.context.footer".into(),
        text: "Gateway actions use Clevis grants, approval and audit.".into(),
        style: UiTextStyle::Small,
    });
    let root = UiNode::Panel {
        id: "banana.context.root".into(),
        title: None,
        tone: None,
        grow: true,
        padding: Some(16),
        max_width: None,
        align: None,
        elevated: false,
        children: vec![UiNode::Column {
            id: "banana.context.body".into(),
            gap: Some(2),
            children,
        }],
    };
    home_contribution(
        CONTEXT_SURFACE_ID,
        "Banana Context",
        UiSlot::Right,
        10,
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
        let mut message_nodes = message_cards(
            &banana_chat.messages,
            "banana.agent.message",
            AGENT_OVERLAY_MESSAGES,
            280,
            10,
        );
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
    home_contribution(AGENT_SURFACE_ID, "Super Banana", UiSlot::Center, 99, root)
}
