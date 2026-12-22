mod error;
mod memory;
mod rpc;

pub use error::{AdapterError, AdapterErrorKind};
pub use memory::MemoryUiAdapter;
pub use rpc::{RpcUiAdapter, TransportError, UiRendererTransport};

use agent_contracts::{ActionKind, AgentAction, Rect, Screenshot, UiElement};

/// Provider-neutral UI automation port. Implementations may wrap r-gpui,
/// CDP, AT-SPI or a test double. There is no shell or script-evaluation method.
pub trait UiAutomationAdapter {
    fn list(&self) -> Result<Vec<UiElement>, AdapterError>;
    fn click(&self, target: &str) -> Result<(), AdapterError>;
    fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError>;
    fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError>;
    fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError>;
    fn screenshot(&self) -> Result<Screenshot, AdapterError>;

    fn perform(&self, action: &AgentAction) -> Result<(), AdapterError> {
        match action.kind {
            ActionKind::List => {
                self.list()?;
                Ok(())
            }
            ActionKind::Click => self.click(required_target(action)?),
            ActionKind::Type => self.type_text(
                required_target(action)?,
                action
                    .text
                    .as_deref()
                    .ok_or_else(|| AdapterError::invalid_request("type requires text"))?,
            ),
            ActionKind::Scroll => self.scroll(
                action.target.as_deref(),
                action
                    .delta
                    .ok_or_else(|| AdapterError::invalid_request("scroll requires delta"))?,
            ),
            ActionKind::Drag => self.drag(
                required_target(action)?,
                action
                    .to
                    .ok_or_else(|| AdapterError::invalid_request("drag requires destination"))?,
            ),
            ActionKind::Screenshot => {
                self.screenshot()?;
                Ok(())
            }
        }
    }
}

fn required_target(action: &AgentAction) -> Result<&str, AdapterError> {
    action
        .target
        .as_deref()
        .ok_or_else(|| AdapterError::invalid_request(format!("{:?} requires target", action.kind)))
}
