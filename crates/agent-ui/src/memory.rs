use std::sync::Mutex;

use agent_contracts::{ActionKind, AgentAction, Rect, Screenshot, UiElement};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct AdapterError(pub String);

/// Provider-neutral UI automation port. Implementations may wrap GPUI, CDP,
/// AT-SPI or a test double. There is no shell or script-evaluation method.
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
                    .ok_or_else(|| AdapterError("type requires text".into()))?,
            ),
            ActionKind::Scroll => self.scroll(
                action.target.as_deref(),
                action
                    .delta
                    .ok_or_else(|| AdapterError("scroll requires delta".into()))?,
            ),
            ActionKind::Drag => self.drag(
                required_target(action)?,
                action
                    .to
                    .ok_or_else(|| AdapterError("drag requires destination".into()))?,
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
        .ok_or_else(|| AdapterError(format!("{:?} requires target", action.kind)))
}

#[derive(Debug, Default)]
pub struct MemoryUiAdapter {
    pub elements: Vec<UiElement>,
    pub clicks: Mutex<Vec<String>>,
    pub typed: Mutex<Vec<(String, String)>>,
    pub screenshots: Mutex<u32>,
}

impl MemoryUiAdapter {
    pub fn demo() -> Self {
        Self {
            elements: vec![
                UiElement {
                    id: "banana.button".into(),
                    label: "Banana target".into(),
                    kind: "button".into(),
                    disabled: false,
                    bounds: Some(Rect::new(520.0, 150.0, 160.0, 56.0)),
                },
                UiElement {
                    id: "banana.input".into(),
                    label: "Banana input".into(),
                    kind: "input".into(),
                    disabled: false,
                    bounds: Some(Rect::new(520.0, 250.0, 240.0, 48.0)),
                },
                UiElement {
                    id: "banana.viewport".into(),
                    label: "Viewport".into(),
                    kind: "scroll".into(),
                    disabled: false,
                    bounds: Some(Rect::new(0.0, 0.0, 960.0, 640.0)),
                },
            ],
            clicks: Mutex::new(Vec::new()),
            typed: Mutex::new(Vec::new()),
            screenshots: Mutex::new(0),
        }
    }
}

impl UiAutomationAdapter for MemoryUiAdapter {
    fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
        Ok(self.elements.clone())
    }
    fn click(&self, target: &str) -> Result<(), AdapterError> {
        self.clicks.lock().unwrap().push(target.into());
        Ok(())
    }
    fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
        self.typed
            .lock()
            .unwrap()
            .push((target.into(), text.into()));
        Ok(())
    }
    fn scroll(&self, _target: Option<&str>, _delta: Rect) -> Result<(), AdapterError> {
        Ok(())
    }
    fn drag(&self, _target: &str, _to: Rect) -> Result<(), AdapterError> {
        Ok(())
    }
    fn screenshot(&self) -> Result<Screenshot, AdapterError> {
        *self.screenshots.lock().unwrap() += 1;
        Ok(Screenshot {
            width: 1,
            height: 1,
            bytes: vec![0xff, 0xd8, 0x4d, 0xff],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_adapter_records_actions() {
        let adapter = MemoryUiAdapter::demo();
        adapter.click("banana.button").unwrap();
        adapter.type_text("banana.input", "hello").unwrap();
        adapter.screenshot().unwrap();
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
        assert_eq!(adapter.typed.lock().unwrap().len(), 1);
        assert_eq!(*adapter.screenshots.lock().unwrap(), 1);
    }
}
