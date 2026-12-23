#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_contracts::{AgentEvent, AgentPreset, Point};
use banana_core::{BananaMachine, BananaState};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use clevis_ui::{
    ActionCallbackRequest, ActionCallbackResponse, PublishRequest, RemoveRequest, UiContribution,
    UiNode, UiSlot, UiTextStyle, UiTone, UI_PROTOCOL_VERSION,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SURFACE_ID: &str = "banana.panel";
const TICK_INTERVAL: Duration = Duration::from_millis(33);

struct BananaPlugin {
    command_tx: Sender<BananaCommand>,
    worker: Option<JoinHandle<()>>,
}

enum BananaCommand {
    Event(AgentEvent, SyncSender<Result<Value, String>>),
    FlyTo(Point, Option<String>, SyncSender<Result<Value, String>>),
    Cancel(SyncSender<Result<Value, String>>),
    UiAction(Vec<u8>, SyncSender<Result<Vec<u8>, String>>),
    Status(SyncSender<Value>),
    Health(SyncSender<Value>),
    Shutdown,
}

/// HostApi callbacks are invoked from the plugin's own worker thread. Clevis
/// NativeBackend already treats plugin code as trusted in-process code.
struct SendHostContext(HostContext);
unsafe impl Send for SendHostContext {}

impl SendHostContext {
    fn into_inner(self) -> HostContext {
        self.0
    }
}

struct BananaWorker {
    host: HostContext,
    instance_token: String,
    machine: BananaMachine,
    published: bool,
    last_error: Option<String>,
    last_published_signature: Option<String>,
    last_session_id: Option<String>,
    last_preset: Option<AgentPreset>,
}

impl BananaWorker {
    fn new(host: HostContext) -> Self {
        Self {
            host,
            instance_token: generate_instance_token(),
            machine: BananaMachine::default(),
            published: false,
            last_error: None,
            last_published_signature: None,
            last_session_id: None,
            last_preset: None,
        }
    }

    fn signature(&self) -> String {
        let position = self.machine.position();
        format!(
            "{:?}:{:.2}:{:.2}:{}:{:?}",
            self.machine.state(),
            position.x,
            position.y,
            self.machine.thought(),
            self.last_error
        )
    }

    fn publish_if_changed(&mut self) {
        let signature = self.signature();
        if self.published && self.last_published_signature.as_ref() == Some(&signature) {
            return;
        }
        if let Err(error) = self.publish() {
            self.last_error = Some(error);
        }
    }

    fn publish(&mut self) -> Result<(), String> {
        let request = PublishRequest {
            contribution: build_contribution(&self.machine, self.last_error.as_deref()),
            instance_token: Some(self.instance_token.clone()),
        };
        let payload = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
        self.host
            .invoke(
                rpc::imports::ui_bridge::PATH,
                rpc::imports::ui_bridge::PUBLISH,
                payload,
            )
            .map_err(|error| error.to_string())?;
        self.published = true;
        self.last_error = None;
        self.last_published_signature = Some(self.signature());
        Ok(())
    }

    fn remove_best_effort(&mut self) {
        if !self.published {
            return;
        }
        let request = RemoveRequest {
            surface_id: SURFACE_ID.into(),
            instance_token: Some(self.instance_token.clone()),
        };
        if let Ok(payload) = serde_json::to_vec(&request) {
            let _ = self.host.invoke(
                rpc::imports::ui_bridge::PATH,
                rpc::imports::ui_bridge::REMOVE,
                payload,
            );
        }
        self.published = false;
        self.last_published_signature = None;
    }

    fn status(&self) -> Value {
        json!({
            "plugin": "agent-banana",
            "state": format!("{:?}", self.machine.state()).to_ascii_lowercase(),
            "position": self.machine.position(),
            "thought": self.machine.thought(),
            "published": self.published,
            "last_error": self.last_error,
            "session_id": self.last_session_id.as_deref(),
            "preset": self.last_preset,
            "renderer": "/ui/render/r-gpui",
            "transport": "/ui/bridge"
        })
    }

    fn apply_event(&mut self, event: AgentEvent) -> Result<(), String> {
        self.last_session_id = event.session_id().map(str::to_string);
        self.last_preset = Some(event.preset());
        let result = match event {
            AgentEvent::Thinking { goal, .. } => self.machine.think(goal),
            AgentEvent::Flying { target, action, .. } => self.machine.fly_to(target, 0.65, action),
            AgentEvent::Acting { action, .. } => {
                if matches!(self.machine.state(), BananaState::Flying { .. }) {
                    self.machine.tick(1.0);
                }
                if matches!(self.machine.state(), BananaState::Idle) {
                    self.machine.act(action)
                } else {
                    Ok(())
                }
            }
            AgentEvent::Idle { .. } => {
                self.machine.cancel();
                Ok(())
            }
            AgentEvent::Failed { error, .. } => {
                self.last_error = Some(error);
                self.machine.cancel();
                Ok(())
            }
        };
        result?;
        self.publish_if_changed();
        Ok(())
    }

    fn tick(&mut self) {
        if matches!(self.machine.state(), BananaState::Flying { .. }) {
            self.machine.tick(TICK_INTERVAL.as_secs_f64());
            self.publish_if_changed();
        }
    }

    fn handle_action(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let request: ActionCallbackRequest =
            serde_json::from_slice(payload).map_err(|error| error.to_string())?;
        if request.surface_id != SURFACE_ID {
            return Err("unknown Banana surface".into());
        }
        let result = match (request.node_id.as_str(), request.action.as_str()) {
            ("banana.demo_fly", "demo.fly") => {
                self.machine
                    .fly_to(Point::new(600.0, 178.0), 0.65, "demo fly")?;
                self.publish_if_changed();
                json!({"flying": true})
            }
            ("banana.cancel", "cancel") => {
                self.machine.cancel();
                self.publish_if_changed();
                json!({"cancelled": true})
            }
            _ => return Err("unknown Banana UI action".into()),
        };
        let response = ActionCallbackResponse {
            result: Some(result),
            updated: Some(build_contribution(
                &self.machine,
                self.last_error.as_deref(),
            )),
        };
        serde_json::to_vec(&response).map_err(|error| error.to_string())
    }

    fn run(&mut self, receiver: Receiver<BananaCommand>) {
        self.publish_if_changed();
        loop {
            match receiver.recv_timeout(TICK_INTERVAL) {
                Ok(BananaCommand::Event(event, respond)) => {
                    let result = self.apply_event(event).map(|_| self.status());
                    let _ = respond.send(result);
                }
                Ok(BananaCommand::FlyTo(target, action, respond)) => {
                    let result = self
                        .machine
                        .fly_to(
                            target,
                            0.65,
                            action.unwrap_or_else(|| "direct flight".into()),
                        )
                        .map(|_| {
                            self.publish_if_changed();
                            self.status()
                        });
                    let _ = respond.send(result);
                }
                Ok(BananaCommand::Cancel(respond)) => {
                    self.machine.cancel();
                    self.publish_if_changed();
                    let _ = respond.send(Ok(self.status()));
                }
                Ok(BananaCommand::UiAction(payload, respond)) => {
                    let _ = respond.send(self.handle_action(&payload));
                }
                Ok(BananaCommand::Status(respond)) => {
                    let _ = respond.send(self.status());
                }
                Ok(BananaCommand::Health(respond)) => {
                    if !self.published {
                        self.publish_if_changed();
                    }
                    let _ = respond.send(self.status());
                }
                Ok(BananaCommand::Shutdown) => {
                    self.remove_best_effort();
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => self.tick(),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.remove_best_effort();
                    break;
                }
            }
        }
    }
}

impl BananaPlugin {
    fn shutdown(&mut self) {
        let _ = self.command_tx.send(BananaCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for BananaPlugin {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Plugin for BananaPlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let (command_tx, command_rx) = mpsc::channel();
        let send_host = SendHostContext(host);
        let worker = thread::Builder::new()
            .name("agent-banana-ui".into())
            .spawn(move || BananaWorker::new(send_host.into_inner()).run(command_rx))
            .map_err(|error| RpcError::new("THREAD_ERROR", error.to_string()))?;
        Ok(Self {
            command_tx,
            worker: Some(worker),
        })
    }

    fn health(&mut self) -> Result<(), RpcError> {
        let (respond_tx, respond_rx) = mpsc::sync_channel(1);
        self.command_tx
            .send(BananaCommand::Health(respond_tx))
            .map_err(|_| RpcError::new("UNAVAILABLE", "Banana worker stopped"))?;
        respond_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| RpcError::new("TIMEOUT", "Banana worker timeout"))?;
        Ok(())
    }

    fn deactivate(&mut self) {
        self.shutdown();
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::ui_agent_banana::PATH {
            return Err(RpcError::new("NOT_FOUND", "unknown agent-banana interface"));
        }
        match request.method.as_str() {
            method if method == rpc::provides::ui_agent_banana::STATUS => {
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(BananaCommand::Status(respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana worker timeout"))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana::EVENT => {
                let event: AgentEvent = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(BananaCommand::Event(event, respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana worker timeout"))?
                    .map_err(|error| RpcError::new("STATE_ERROR", error))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana::FLY_TO => {
                let input: FlyRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(BananaCommand::FlyTo(input.target, input.action, respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana worker timeout"))?
                    .map_err(|error| RpcError::new("STATE_ERROR", error))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana::CANCEL => {
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(BananaCommand::Cancel(respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana worker timeout"))?
                    .map_err(|error| RpcError::new("STATE_ERROR", error))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana::UI_ACTION => {
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(BananaCommand::UiAction(request.payload, respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana worker stopped"))?;
                let response = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana worker timeout"))?
                    .map_err(|error| RpcError::new("BAD_REQUEST", error))?;
                Ok(response)
            }
            _ => Err(RpcError::new("NOT_FOUND", "unknown Banana-banana method")),
        }
    }
}

fn build_contribution(machine: &BananaMachine, last_error: Option<&str>) -> UiContribution {
    let (state, tone) = match machine.state() {
        BananaState::Idle => ("idle", UiTone::Success),
        BananaState::Thinking => ("thinking", UiTone::Info),
        BananaState::Flying { .. } => ("flying", UiTone::Warning),
        BananaState::Acting { .. } => ("acting", UiTone::Info),
    };
    let position = machine.position();
    let mut children = vec![
        UiNode::Row {
            id: "banana.header".into(),
            gap: Some(2),
            children: vec![
                UiNode::Text {
                    id: "banana.mascot".into(),
                    text: format!("🍌 Banana @ {:.0},{:.0}", position.x, position.y),
                    style: UiTextStyle::Heading,
                },
                UiNode::Badge { id: "banana.state".into(), text: state.into(), tone },
                UiNode::Spacer {
                    id: "banana.header.spacer".into(),
                    size: None,
                    grow: true,
                },
            ],
        },
        UiNode::Grid {
            id: "banana.facts".into(),
            columns: 2,
            children: vec![
                UiNode::KeyValue {
                    id: "banana.position".into(),
                    label: "Position".into(),
                    value: format!("{:.0}, {:.0}", position.x, position.y),
                    tone: UiTone::Neutral,
                },
                UiNode::KeyValue {
                    id: "banana.thought".into(),
                    label: "Thought".into(),
                    value: if machine.thought().is_empty() {
                        "—".into()
                    } else {
                        machine.thought().into()
                    },
                    tone: UiTone::Neutral,
                },
            ],
        },
        UiNode::Text {
            id: "banana.hint".into(),
            text: "Position updates are produced by Banana's tween and pushed through /ui/bridge; /ui/render/r-gpui only renders the declarative surface.".into(),
            style: UiTextStyle::Small,
        },
    ];
    if let Some(error) = last_error {
        children.push(UiNode::Text {
            id: "banana.error".into(),
            text: format!("Bridge error: {error}"),
            style: UiTextStyle::Strong,
        });
    }
    children.push(UiNode::Spacer {
        id: "banana.footer.spacer".into(),
        size: None,
        grow: true,
    });
    children.push(UiNode::Row {
        id: "banana.actions".into(),
        gap: Some(2),
        children: vec![
            UiNode::Button {
                id: "banana.demo_fly".into(),
                label: "Demo fly".into(),
                action: "demo.fly".into(),
                payload: None,
                tone: UiTone::Info,
                selected: false,
                disabled: false,
                compact: true,
            },
            UiNode::Button {
                id: "banana.cancel".into(),
                label: "Cancel".into(),
                action: "cancel".into(),
                payload: None,
                tone: UiTone::Neutral,
                selected: false,
                disabled: false,
                compact: true,
            },
        ],
    });
    UiContribution {
        protocol: UI_PROTOCOL_VERSION,
        surface_id: SURFACE_ID.into(),
        title: Some("Banana Agent".into()),
        window: "settings".into(),
        category: None,
        slot: UiSlot::Center,
        order: 10,
        root: UiNode::Panel {
            id: "banana.root".into(),
            title: Some("BANANA // SETTINGS PAGE".into()),
            tone: None,
            grow: true,
            children: vec![UiNode::Column {
                id: "banana.body".into(),
                gap: Some(3),
                children,
            }],
        },
    }
}

#[derive(Debug, Deserialize)]
struct FlyRequest {
    target: Point,
    action: Option<String>,
}

fn generate_instance_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!(
        "{nanos:x}-{:x}-{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

export_plugin!(BananaPlugin, "agent-banana", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banana_surface_is_valid_and_position_is_data() {
        let mut machine = BananaMachine::default();
        machine
            .fly_to(Point::new(600.0, 178.0), 0.65, "demo fly")
            .unwrap();
        machine.tick(1.0);
        let contribution = build_contribution(&machine, None);
        clevis_ui::validate_contribution(&contribution).unwrap();
        let rendered = serde_json::to_string(&contribution).unwrap();
        assert!(rendered.contains("600"));
        assert!(rendered.contains("/ui/bridge") || rendered.contains("Position updates"));
    }

    #[test]
    fn banana_surface_uses_settings_page_full_width_layout() {
        let contribution = build_contribution(&BananaMachine::default(), None);
        assert_eq!(contribution.window, "settings");
        assert_eq!(contribution.slot, UiSlot::Center);
        let UiNode::Panel { grow, children, .. } = &contribution.root else {
            panic!("Banana root should be a panel");
        };
        assert!(*grow);
        let UiNode::Column { children, .. } = &children[0] else {
            panic!("Banana panel should contain a body column");
        };
        assert!(children
            .iter()
            .any(|child| matches!(child, UiNode::Grid { columns: 2, .. })));
        assert!(children
            .iter()
            .any(|child| matches!(child, UiNode::Spacer { grow: true, .. })));
    }
}
