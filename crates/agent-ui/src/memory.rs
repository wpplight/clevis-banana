use std::sync::Mutex;

use agent_contracts::{Rect, Screenshot, UiElement};

use crate::{AdapterError, UiAutomationAdapter};

#[derive(Debug, Default)]
pub struct MemoryUiAdapter {
    pub elements: Vec<UiElement>,
    pub clicks: Mutex<Vec<String>>,
    pub typed: Mutex<Vec<(String, String)>>,
    pub scrolls: Mutex<Vec<(Option<String>, Rect)>>,
    pub drags: Mutex<Vec<(String, Rect)>>,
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
            scrolls: Mutex::new(Vec::new()),
            drags: Mutex::new(Vec::new()),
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
    fn scroll(&self, target: Option<&str>, delta: Rect) -> Result<(), AdapterError> {
        self.scrolls
            .lock()
            .unwrap()
            .push((target.map(str::to_string), delta));
        Ok(())
    }
    fn drag(&self, target: &str, to: Rect) -> Result<(), AdapterError> {
        self.drags.lock().unwrap().push((target.into(), to));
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
    use agent_contracts::AgentAction;

    #[test]
    fn memory_adapter_records_actions() {
        let adapter = MemoryUiAdapter::demo();
        adapter.click("banana.button").unwrap();
        adapter.type_text("banana.input", "hello").unwrap();
        adapter
            .scroll(Some("banana.viewport"), Rect::new(0.0, -120.0, 0.0, 0.0))
            .unwrap();
        adapter
            .drag("banana.button", Rect::new(600.0, 200.0, 0.0, 0.0))
            .unwrap();
        adapter.screenshot().unwrap();
        assert_eq!(adapter.clicks.lock().unwrap().len(), 1);
        assert_eq!(adapter.typed.lock().unwrap().len(), 1);
        assert_eq!(adapter.scrolls.lock().unwrap().len(), 1);
        assert_eq!(adapter.drags.lock().unwrap().len(), 1);
        assert_eq!(*adapter.screenshots.lock().unwrap(), 1);
    }

    #[test]
    fn perform_validates_required_fields() {
        let adapter = MemoryUiAdapter::demo();
        let err = adapter
            .perform(&AgentAction {
                kind: agent_contracts::ActionKind::Type,
                target: Some("banana.input".into()),
                text: None,
                delta: None,
                to: None,
            })
            .unwrap_err();
        assert_eq!(err.kind, crate::AdapterErrorKind::InvalidRequest);
    }
}
