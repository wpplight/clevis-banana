#[rustfmt::skip]
#[path = "generated/rpc/mod.rs"]
mod rpc;

use agent_contracts::{AgentEvent, AgentPreset, Point};
use banana_core::{BananaMachine, BananaState};
use clevis_plugin_sdk::{export_plugin, HostContext, Plugin};
use clevis_rpc::{RpcError, RpcRequest};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TICK_INTERVAL: Duration = Duration::from_millis(33);

struct BananaStatePlugin {
    command_tx: Sender<StateCommand>,
    worker: Option<JoinHandle<()>>,
}

enum StateCommand {
    Event(AgentEvent, SyncSender<Result<Value, String>>),
    FlyTo(Point, Option<String>, SyncSender<Result<Value, String>>),
    Cancel(SyncSender<Result<Value, String>>),
    Status(SyncSender<Value>),
    Health(SyncSender<Value>),
    StreamSet(String, Value, SyncSender<Value>),
    StreamState(String, SyncSender<Value>),
    Shutdown,
}

struct SendHostContext(HostContext);
unsafe impl Send for SendHostContext {}

impl SendHostContext {
    fn into_inner(self) -> HostContext {
        self.0
    }
}

struct StateWorker {
    _host: HostContext,
    machine: BananaMachine,
    last_error: Option<String>,
    last_session_id: Option<String>,
    last_preset: Option<AgentPreset>,
    last_tick: Instant,
    streams: HashMap<String, Value>,
}

impl StateWorker {
    fn new(host: HostContext) -> Self {
        Self {
            _host: host,
            machine: BananaMachine::default(),
            last_error: None,
            last_session_id: None,
            last_preset: None,
            last_tick: Instant::now(),
            streams: HashMap::new(),
        }
    }

    fn status(&self) -> Value {
        status_payload(
            &self.machine,
            self.last_error.as_deref(),
            self.last_session_id.as_deref(),
            self.last_preset,
        )
    }

    fn apply_event(&mut self, event: AgentEvent) -> Result<(), String> {
        self.last_session_id = event.session_id().map(str::to_string);
        self.last_preset = Some(event.preset());
        match event {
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
        }
    }

    fn advance(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        if elapsed > 0.0 && matches!(self.machine.state(), BananaState::Flying { .. }) {
            self.machine.tick(elapsed)
        } else {
            false
        }
    }

    fn run(&mut self, receiver: Receiver<StateCommand>) {
        loop {
            let command = receiver.recv_timeout(TICK_INTERVAL);
            self.advance();
            match command {
                Ok(StateCommand::Event(event, respond)) => {
                    let result = self.apply_event(event).map(|_| self.status());
                    let _ = respond.send(result);
                }
                Ok(StateCommand::FlyTo(target, action, respond)) => {
                    let result = self
                        .machine
                        .fly_to(
                            target,
                            0.65,
                            action.unwrap_or_else(|| "direct flight".into()),
                        )
                        .map(|_| self.status());
                    let _ = respond.send(result);
                }
                Ok(StateCommand::Cancel(respond)) => {
                    self.machine.cancel();
                    let _ = respond.send(Ok(self.status()));
                }
                Ok(StateCommand::Status(respond)) => {
                    let _ = respond.send(self.status());
                }
                Ok(StateCommand::Health(respond)) => {
                    let _ = respond.send(self.status());
                }
                Ok(StateCommand::StreamSet(session_id, state, respond)) => {
                    if state.is_null() {
                        self.streams.remove(&session_id);
                    } else {
                        self.streams.insert(session_id, state);
                    }
                    let _ = respond.send(json!({"ok": true}));
                }
                Ok(StateCommand::StreamState(session_id, respond)) => {
                    let _ = respond.send(json!({
                        "state": self.streams.get(&session_id).cloned().unwrap_or(Value::Null),
                    }));
                }
                Ok(StateCommand::Shutdown) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

fn status_payload(
    machine: &BananaMachine,
    last_error: Option<&str>,
    last_session_id: Option<&str>,
    last_preset: Option<AgentPreset>,
) -> Value {
    json!({
        "plugin": "agent-banana-state",
        "state": format!("{:?}", machine.state()).to_ascii_lowercase(),
        "position": machine.position(),
        "thought": machine.thought(),
        "last_error": last_error,
        "session_id": last_session_id,
        "preset": last_preset,
    })
}

impl BananaStatePlugin {
    fn shutdown(&mut self) {
        let _ = self.command_tx.send(StateCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for BananaStatePlugin {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Plugin for BananaStatePlugin {
    const INTERFACE_HASH: u64 = rpc::INTERFACE_HASH;
    const STATE_SCHEMA: u32 = rpc::STATE_SCHEMA;
    const CAPABILITIES: u64 = clevis_plugin_sdk::clevis_abi::CAP_SYNC;

    fn new(host: HostContext, _config: &[u8]) -> Result<Self, RpcError> {
        let (command_tx, command_rx) = mpsc::channel();
        let send_host = SendHostContext(host);
        let worker = thread::Builder::new()
            .name("agent-banana-state".into())
            .spawn(move || StateWorker::new(send_host.into_inner()).run(command_rx))
            .map_err(|error| RpcError::new("THREAD_ERROR", error.to_string()))?;
        Ok(Self {
            command_tx,
            worker: Some(worker),
        })
    }

    fn health(&mut self) -> Result<(), RpcError> {
        let (respond_tx, respond_rx) = mpsc::sync_channel(1);
        self.command_tx
            .send(StateCommand::Health(respond_tx))
            .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
        respond_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?;
        Ok(())
    }

    fn deactivate(&mut self) {
        self.shutdown();
    }

    fn invoke(&mut self, request: RpcRequest) -> Result<Vec<u8>, RpcError> {
        if request.service != rpc::provides::ui_agent_banana_state::PATH {
            return Err(RpcError::new(
                "NOT_FOUND",
                "unknown agent-banana-state interface",
            ));
        }
        match request.method.as_str() {
            method if method == rpc::provides::ui_agent_banana_state::STATUS => {
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(StateCommand::Status(respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana_state::EVENT => {
                let event: AgentEvent = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(StateCommand::Event(event, respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?
                    .map_err(|error| RpcError::new("STATE_ERROR", error))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana_state::FLY_TO => {
                let input: FlyRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(StateCommand::FlyTo(input.target, input.action, respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?
                    .map_err(|error| RpcError::new("STATE_ERROR", error))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana_state::STREAM_SET => {
                let input: StreamSetRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(StateCommand::StreamSet(
                        input.session_id,
                        input.state,
                        respond_tx,
                    ))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
                let response = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?;
                serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana_state::STREAM_STATE => {
                let input: StreamStateRequest = serde_json::from_slice(&request.payload)
                    .map_err(|error| RpcError::new("BAD_REQUEST", error.to_string()))?;
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(StateCommand::StreamState(input.session_id, respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
                let response = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?;
                serde_json::to_vec(&response)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            method if method == rpc::provides::ui_agent_banana_state::CANCEL => {
                let (respond_tx, respond_rx) = mpsc::sync_channel(1);
                self.command_tx
                    .send(StateCommand::Cancel(respond_tx))
                    .map_err(|_| RpcError::new("UNAVAILABLE", "Banana state worker stopped"))?;
                let status = respond_rx
                    .recv_timeout(Duration::from_secs(3))
                    .map_err(|_| RpcError::new("TIMEOUT", "Banana state worker timeout"))?
                    .map_err(|error| RpcError::new("STATE_ERROR", error))?;
                serde_json::to_vec(&status)
                    .map_err(|error| RpcError::new("ENCODE", error.to_string()))
            }
            _ => Err(RpcError::new(
                "NOT_FOUND",
                "unknown agent-banana-state method",
            )),
        }
    }
}

#[derive(Debug, Deserialize)]
struct StreamSetRequest {
    session_id: String,
    #[serde(default)]
    state: Value,
}

#[derive(Debug, Deserialize)]
struct StreamStateRequest {
    session_id: String,
}

#[derive(Debug, Deserialize)]
struct FlyRequest {
    target: Point,
    action: Option<String>,
}

export_plugin!(BananaStatePlugin, "agent-banana-state", "0.1.0");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_payload_reflects_machine_and_scope() {
        let mut machine = BananaMachine::default();
        machine
            .fly_to(Point::new(600.0, 178.0), 0.65, "demo fly")
            .unwrap();
        machine.tick(1.0);
        let status = status_payload(
            &machine,
            None,
            Some("banana-singleton"),
            Some(AgentPreset::Banana),
        );
        assert_eq!(status["plugin"], "agent-banana-state");
        let state = status["state"].as_str().unwrap();
        assert!(state.starts_with("acting"), "{state}");
        assert!(state.contains("demo fly"), "{state}");
        assert_eq!(status["session_id"], "banana-singleton");
        assert_eq!(status["preset"], "banana");
        assert_eq!(status["position"]["x"], 600.0);
        assert!(status["last_error"].is_null());
    }
}
