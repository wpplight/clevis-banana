use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_contracts::{Rect, Screenshot, UiElement};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::error::{AdapterError, AdapterErrorKind};
use crate::UiAutomationAdapter;

/// Existing Clevis r-gpui control service path (pinned Clevis bfe8f5d).
pub const RENDERER_PATH: &str = "/ui/render/r-gpui";
const METHOD_ELEMENTS: &str = "elements";
const METHOD_CLICK: &str = "click";
const METHOD_TYPE_TEXT: &str = "type_text";
const METHOD_SCREENSHOT: &str = "screenshot";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    pub code: Option<String>,
    pub message: String,
}

impl TransportError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: Some(code.into()),
            message: message.into(),
        }
    }

    pub fn message(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }
}

/// Declared-interface transport used to reach /ui/render/r-gpui without
/// linking GPUI or any renderer implementation type into this crate.
pub trait UiRendererTransport {
    fn invoke(&self, method: &str, payload: &Value) -> Result<Value, TransportError>;
}

/// Real adapter for the existing r-gpui control service.
///
/// r-gpui exposes elements, click, type_text, screenshot, info and activate.
/// It has no scroll, drag or element-bounds RPC, so those adapter operations
/// validate the target and then fail with an explicit Unsupported error
/// instead of inventing a control path.
pub struct RpcUiAdapter<T> {
    transport: T,
    screenshot_dir: PathBuf,
    counter: AtomicU64,
}

impl<T: UiRendererTransport> RpcUiAdapter<T> {
    pub fn new(transport: T, screenshot_dir: PathBuf) -> Self {
        let screenshot_dir = if screenshot_dir.is_absolute() {
            screenshot_dir
        } else {
            std::env::current_dir()
                .map(|dir| dir.join(&screenshot_dir))
                .unwrap_or(screenshot_dir)
        };
        Self {
            transport,
            screenshot_dir,
            counter: AtomicU64::new(1),
        }
    }

    pub fn with_default_screenshot_dir(transport: T) -> Self {
        Self::new(transport, std::env::temp_dir().join("clevis-agent-ui"))
    }

    pub fn screenshot_dir(&self) -> &Path {
        &self.screenshot_dir
    }

    fn call(&self, method: &str, payload: Value) -> Result<Value, AdapterError> {
        self.transport
            .invoke(method, &payload)
            .map_err(|error| AdapterError::from_rpc(error.code.as_deref(), error.message))
    }

    fn elements(&self) -> Result<Vec<RendererElement>, AdapterError> {
        let value = self.call(METHOD_ELEMENTS, json!({}))?;
        ensure_ok(&value, METHOD_ELEMENTS)?;
        let elements = value.get("elements").cloned().ok_or_else(|| {
            AdapterError::new(
                AdapterErrorKind::InvalidResponse,
                format!("r-gpui {METHOD_ELEMENTS} response is missing elements"),
            )
        })?;
        let elements: Vec<RendererElement> = serde_json::from_value(elements).map_err(|error| {
            AdapterError::new(
                AdapterErrorKind::InvalidResponse,
                format!("decode r-gpui {METHOD_ELEMENTS} elements: {error}"),
            )
        })?;
        if let Some(count) = value.get("count").and_then(Value::as_u64) {
            if count != elements.len() as u64 {
                return Err(AdapterError::new(
                    AdapterErrorKind::InvalidResponse,
                    format!(
                        "r-gpui {METHOD_ELEMENTS} count {count} does not match {} elements",
                        elements.len()
                    ),
                ));
            }
        }
        Ok(elements)
    }

    fn resolve_element(&self, raw: &str) -> Result<RendererElement, AdapterError> {
        let selector = Selector::parse(raw)?;
        let elements = self.elements()?;
        selector.resolve(&elements, raw)
    }

    fn require_enabled(element: &RendererElement, raw: &str) -> Result<(), AdapterError> {
        if element.disabled {
            return Err(AdapterError::new(
                AdapterErrorKind::ElementDisabled,
                format!("element is disabled: {raw} ({})", element.effective_id()),
            ));
        }
        Ok(())
    }

    fn unsupported(&self, capability: &str, target: Option<&RendererElement>) -> AdapterError {
        let target_text = target
            .map(|element| format!(" for element {}", element.effective_id()))
            .unwrap_or_default();
        AdapterError::new(
            AdapterErrorKind::Unsupported,
            format!(
                "r-gpui at {RENDERER_PATH} does not expose a {capability} RPC{target_text}; available RPCs are elements, click, type_text, screenshot, info and activate"
            ),
        )
    }
}

impl<T: UiRendererTransport> UiAutomationAdapter for RpcUiAdapter<T> {
    fn list(&self) -> Result<Vec<UiElement>, AdapterError> {
        self.elements().map(|elements| {
            elements
                .iter()
                .map(RendererElement::to_contract_element)
                .collect()
        })
    }

    fn click(&self, target: &str) -> Result<(), AdapterError> {
        let element = self.resolve_element(target)?;
        Self::require_enabled(&element, target)?;
        let element_id = element.id.clone();
        let value = self.call(METHOD_CLICK, json!({ "id": element_id }))?;
        ensure_ok(&value, METHOD_CLICK)?;
        Ok(())
    }

    fn type_text(&self, target: &str, text: &str) -> Result<(), AdapterError> {
        let element = self.resolve_element(target)?;
        Self::require_enabled(&element, target)?;
        let element_id = element.id.clone();
        let value = self.call(METHOD_TYPE_TEXT, json!({ "id": element_id, "text": text }))?;
        ensure_ok(&value, METHOD_TYPE_TEXT)?;
        Ok(())
    }

    fn scroll(&self, target: Option<&str>, _delta: Rect) -> Result<(), AdapterError> {
        let element = match target {
            Some(raw) => {
                let element = self.resolve_element(raw)?;
                Self::require_enabled(&element, raw)?;
                Some(element)
            }
            None => None,
        };
        Err(self.unsupported("scroll", element.as_ref()))
    }

    fn drag(&self, target: &str, _to: Rect) -> Result<(), AdapterError> {
        let element = self.resolve_element(target)?;
        Self::require_enabled(&element, target)?;
        Err(self.unsupported("drag", Some(&element)))
    }

    fn screenshot(&self) -> Result<Screenshot, AdapterError> {
        fs::create_dir_all(&self.screenshot_dir).map_err(|error| {
            AdapterError::new(
                AdapterErrorKind::Io,
                format!(
                    "create screenshot directory {}: {error}",
                    self.screenshot_dir.display()
                ),
            )
        })?;
        let sequence = self.counter.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let requested_path = self.screenshot_dir.join(format!(
            "clevis-agent-ui-{}-{nanos}-{sequence}.png",
            std::process::id()
        ));
        let requested = requested_path.display().to_string();
        let value = self.call(METHOD_SCREENSHOT, json!({ "out": requested }))?;
        let result = (|| {
            ensure_ok(&value, METHOD_SCREENSHOT)?;
            let actual_path = value
                .get("path")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| requested_path.clone());
            let width = value
                .get("width")
                .and_then(Value::as_u64)
                .and_then(|size| u32::try_from(size).ok())
                .ok_or_else(|| invalid_screenshot("width"))?;
            let height = value
                .get("height")
                .and_then(Value::as_u64)
                .and_then(|size| u32::try_from(size).ok())
                .ok_or_else(|| invalid_screenshot("height"))?;
            if width == 0 || height == 0 {
                return Err(invalid_screenshot("non-zero dimensions"));
            }
            let bytes = fs::read(&actual_path).map_err(|error| {
                AdapterError::new(
                    AdapterErrorKind::Io,
                    format!("read screenshot {}: {error}", actual_path.display()),
                )
            })?;
            if bytes.is_empty() {
                return Err(invalid_screenshot("non-empty PNG bytes"));
            }
            Ok(Screenshot {
                width,
                height,
                bytes,
            })
        })();
        let _ = fs::remove_file(&requested_path);
        let _ = fs::remove_file(
            value
                .get("path")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| requested_path.clone()),
        );
        result
    }
}

fn invalid_screenshot(field: &str) -> AdapterError {
    AdapterError::new(
        AdapterErrorKind::InvalidResponse,
        format!("r-gpui {METHOD_SCREENSHOT} response is missing {field}"),
    )
}

fn ensure_ok(value: &Value, method: &str) -> Result<(), AdapterError> {
    match value.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(()),
        Some(false) => {
            let message = value
                .get("error")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("renderer reported ok=false");
            Err(AdapterError::new(
                AdapterErrorKind::RendererError,
                format!("r-gpui {method} failed: {message}"),
            ))
        }
        None => Ok(()),
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RendererElement {
    id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    disabled: bool,
}

impl RendererElement {
    fn effective_id(&self) -> &str {
        if self.node_id.trim().is_empty() {
            &self.id
        } else {
            &self.node_id
        }
    }

    fn to_contract_element(&self) -> UiElement {
        UiElement {
            id: self.effective_id().to_string(),
            label: self.label.clone(),
            kind: self.kind.clone(),
            disabled: self.disabled,
            bounds: None,
        }
    }
}

#[derive(Debug, Clone)]
enum Selector {
    Id(String),
    NodeId(String),
    Label(String),
    Bare(String),
}

impl Selector {
    fn parse(raw: &str) -> Result<Self, AdapterError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(AdapterError::invalid_request(
                "element selector cannot be empty",
            ));
        }
        if let Some(value) = trimmed.strip_prefix('#') {
            return non_empty_selector(Self::Id(value.trim().to_string()));
        }
        if let Some(value) = trimmed.strip_prefix("id:") {
            return non_empty_selector(Self::Id(value.trim().to_string()));
        }
        if let Some(value) = trimmed
            .strip_prefix("node_id:")
            .or_else(|| trimmed.strip_prefix("node:"))
        {
            return non_empty_selector(Self::NodeId(value.trim().to_string()));
        }
        if let Some(value) = trimmed
            .strip_prefix("label:")
            .or_else(|| trimmed.strip_prefix("text:"))
        {
            return non_empty_selector(Self::Label(value.trim().to_string()));
        }
        Ok(Self::Bare(trimmed.to_string()))
    }

    fn resolve<'a>(
        &self,
        elements: &'a [RendererElement],
        raw: &str,
    ) -> Result<RendererElement, AdapterError> {
        let matches = match self {
            Self::Id(value) => elements.iter().filter(|e| e.id == *value).collect(),
            Self::NodeId(value) => elements.iter().filter(|e| e.node_id == *value).collect(),
            Self::Label(value) => elements.iter().filter(|e| e.label == *value).collect(),
            Self::Bare(value) => {
                let exact_id: Vec<_> = elements.iter().filter(|e| e.id == *value).collect();
                if !exact_id.is_empty() {
                    return unique_match(exact_id, raw);
                }
                let node_id: Vec<_> = elements.iter().filter(|e| e.node_id == *value).collect();
                if !node_id.is_empty() {
                    return unique_match(node_id, raw);
                }
                let label: Vec<_> = elements.iter().filter(|e| e.label == *value).collect();
                if !label.is_empty() {
                    return unique_match(label, raw);
                }
                Vec::new()
            }
        };
        if matches.is_empty() {
            return Err(AdapterError::element_not_found(format!(
                "element not found: {raw}"
            )));
        }
        unique_match(matches, raw)
    }
}

fn non_empty_selector(selector: Selector) -> Result<Selector, AdapterError> {
    let empty = match &selector {
        Selector::Id(value)
        | Selector::NodeId(value)
        | Selector::Label(value)
        | Selector::Bare(value) => value.is_empty(),
    };
    if empty {
        return Err(AdapterError::invalid_request(
            "element selector value cannot be empty",
        ));
    }
    Ok(selector)
}

fn unique_match(
    matches: Vec<&RendererElement>,
    raw: &str,
) -> Result<RendererElement, AdapterError> {
    if matches.len() > 1 {
        let ids = matches
            .iter()
            .map(|element| element.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AdapterError::new(
            AdapterErrorKind::AmbiguousElement,
            format!("element selector is ambiguous: {raw} matches {ids}"),
        ));
    }
    matches
        .into_iter()
        .next()
        .cloned()
        .ok_or_else(|| AdapterError::element_not_found(format!("element not found: {raw}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct FakeRenderer {
        elements: Mutex<Vec<Value>>,
        calls: Mutex<Vec<(String, Value)>>,
        click_error: Mutex<Option<TransportError>>,
        type_text_error: Mutex<Option<TransportError>>,
        type_text_failure: Mutex<Option<String>>,
        screenshot_error: Mutex<Option<TransportError>>,
        screenshot_bytes: Mutex<Option<Vec<u8>>>,
        write_screenshot: Mutex<bool>,
    }

    impl FakeRenderer {
        fn new(elements: Vec<Value>) -> Self {
            Self {
                elements: Mutex::new(elements),
                calls: Mutex::new(Vec::new()),
                click_error: Mutex::new(None),
                type_text_error: Mutex::new(None),
                type_text_failure: Mutex::new(None),
                screenshot_error: Mutex::new(None),
                screenshot_bytes: Mutex::new(Some(vec![
                    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a,
                ])),
                write_screenshot: Mutex::new(true),
            }
        }

        fn calls(&self) -> Vec<(String, Value)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl UiRendererTransport for FakeRenderer {
        fn invoke(&self, method: &str, payload: &Value) -> Result<Value, TransportError> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), payload.clone()));
            match method {
                "elements" => {
                    let elements = self.elements.lock().unwrap().clone();
                    Ok(json!({"ok": true, "count": elements.len(), "elements": elements}))
                }
                "click" => {
                    if let Some(error) = self.click_error.lock().unwrap().clone() {
                        return Err(error);
                    }
                    Ok(json!({"ok": true, "clicked": payload.get("id")}))
                }
                "type_text" => {
                    if let Some(error) = self.type_text_error.lock().unwrap().clone() {
                        return Err(error);
                    }
                    if let Some(error) = self.type_text_failure.lock().unwrap().clone() {
                        return Ok(json!({"ok": false, "error": error}));
                    }
                    Ok(json!({
                        "ok": true,
                        "typed": {
                            "id": payload.get("id"),
                            "text": payload.get("text")
                        }
                    }))
                }
                "screenshot" => {
                    if let Some(error) = self.screenshot_error.lock().unwrap().clone() {
                        return Err(error);
                    }
                    let out = payload
                        .get("out")
                        .and_then(Value::as_str)
                        .ok_or_else(|| TransportError::new("BAD_REQUEST", "missing out"))?;
                    let bytes = self
                        .screenshot_bytes
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_default();
                    if *self.write_screenshot.lock().unwrap() {
                        std::fs::write(out, &bytes)
                            .map_err(|error| TransportError::new("IO_ERROR", error.to_string()))?;
                    }
                    Ok(json!({
                        "ok": true,
                        "path": out,
                        "width": 64,
                        "height": 48,
                        "bytes": bytes.len()
                    }))
                }
                other => Err(TransportError::new(
                    "NOT_FOUND",
                    format!("unexpected method {other}"),
                )),
            }
        }
    }

    fn sample_elements() -> Vec<Value> {
        vec![
            json!({
                "id": "remote:agent-banana/banana.panel:banana.demo_fly",
                "node_id": "banana.demo_fly",
                "kind": "button",
                "label": "Demo fly",
                "action": "demo.fly",
                "disabled": false,
                "origin": "remote",
                "owner": "agent-banana",
                "surface_id": "banana.panel"
            }),
            json!({
                "id": "remote:agent-banana/banana.panel:banana.cancel",
                "node_id": "banana.cancel",
                "kind": "button",
                "label": "Cancel",
                "action": "cancel",
                "disabled": true,
                "origin": "remote",
                "owner": "agent-banana",
                "surface_id": "banana.panel"
            }),
            json!({
                "id": "local:shell.settings.orb",
                "node_id": "shell.settings.orb",
                "kind": "button",
                "label": "Settings",
                "action": "admin.settings.toggle",
                "disabled": false,
                "origin": "local"
            }),
        ]
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-ui-test-{}-{name}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn snapshot_maps_renderer_elements_to_contract_elements() {
        let adapter = RpcUiAdapter::new(FakeRenderer::new(sample_elements()), temp_dir("snapshot"));
        let elements = adapter.list().unwrap();
        assert_eq!(elements.len(), 3);
        assert_eq!(elements[0].id, "banana.demo_fly");
        assert_eq!(elements[0].label, "Demo fly");
        assert_eq!(elements[0].kind, "button");
        assert!(!elements[0].disabled);
        assert_eq!(elements[0].bounds, None);
        assert!(elements[1].disabled);
        assert_eq!(elements[2].id, "shell.settings.orb");
    }

    #[test]
    fn click_resolves_id_node_and_label_selectors_to_renderer_id() {
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        adapter.click("banana.demo_fly").unwrap();
        adapter
            .click("#remote:agent-banana/banana.panel:banana.demo_fly")
            .unwrap();
        adapter.click("node:banana.demo_fly").unwrap();
        adapter.click("node_id:banana.demo_fly").unwrap();
        adapter.click("label:Demo fly").unwrap();
        adapter.click("text:Demo fly").unwrap();
        let calls = adapter.transport.calls();
        let clicks: Vec<_> = calls
            .iter()
            .filter(|(method, _)| method == "click")
            .collect();
        assert_eq!(clicks.len(), 6);
        for (_, payload) in clicks {
            assert_eq!(
                payload.get("id").and_then(Value::as_str),
                Some("remote:agent-banana/banana.panel:banana.demo_fly")
            );
        }
    }

    #[test]
    fn missing_disabled_and_ambiguous_targets_fail_before_click_rpc() {
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);

        let missing = adapter.click("banana.missing").unwrap_err();
        assert_eq!(missing.kind, AdapterErrorKind::ElementNotFound);

        let disabled = adapter.click("banana.cancel").unwrap_err();
        assert_eq!(disabled.kind, AdapterErrorKind::ElementDisabled);

        let empty = adapter.click("   ").unwrap_err();
        assert_eq!(empty.kind, AdapterErrorKind::InvalidRequest);

        let calls = adapter.transport.calls();
        assert!(calls.iter().all(|(method, _)| method != "click"));
    }

    #[test]
    fn duplicate_selectors_report_ambiguity() {
        let renderer = FakeRenderer::new(vec![
            json!({"id": "remote:a/s:dup", "node_id": "dup", "label": "Same"}),
            json!({"id": "remote:b/s:dup", "node_id": "dup", "label": "Same"}),
        ]);
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        let error = adapter.click("label:Same").unwrap_err();
        assert_eq!(error.kind, AdapterErrorKind::AmbiguousElement);
        let error = adapter.click("dup").unwrap_err();
        assert_eq!(error.kind, AdapterErrorKind::AmbiguousElement);
    }

    #[test]
    fn click_rpc_errors_map_to_typed_adapter_errors() {
        for (transport_error, expected) in [
            (
                TransportError::new(
                    "PERMISSION_DENIED",
                    "plugin agent-ui called /ui/render/r-gpui",
                ),
                AdapterErrorKind::PermissionDenied,
            ),
            (
                TransportError::new("TIMEOUT", "plugin call timed out"),
                AdapterErrorKind::Timeout,
            ),
            (
                TransportError::new("NOT_FOUND", "no provider for /ui/render/r-gpui"),
                AdapterErrorKind::RendererUnavailable,
            ),
            (
                TransportError::new("UNAVAILABLE", "embedded UI not started"),
                AdapterErrorKind::RendererUnavailable,
            ),
            (
                TransportError::new(
                    "CLICK_FAILED",
                    "unknown interactive element: remote:agent-banana/banana.panel:banana.demo_fly",
                ),
                AdapterErrorKind::ElementNotFound,
            ),
            (
                TransportError::new("CLICK_FAILED", "timed out waiting for UI thread to click x"),
                AdapterErrorKind::Timeout,
            ),
            (
                TransportError::new("CLICK_FAILED", "interactive element is disabled: x"),
                AdapterErrorKind::ElementDisabled,
            ),
        ] {
            let renderer = FakeRenderer::new(sample_elements());
            *renderer.click_error.lock().unwrap() = Some(transport_error);
            let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
            let error = adapter.click("banana.demo_fly").unwrap_err();
            assert_eq!(
                error.kind, expected,
                "unexpected mapping: {}",
                error.message
            );
        }
    }

    #[test]
    fn screenshot_returns_png_bytes_and_removes_temp_file() {
        let dir = temp_dir("screenshot");
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::new(renderer, dir.clone());
        let screenshot = adapter.screenshot().unwrap();
        assert_eq!(screenshot.width, 64);
        assert_eq!(screenshot.height, 48);
        assert_eq!(&screenshot.bytes[..4], &[0x89, b'P', b'N', b'G']);
        let calls = adapter.transport.calls();
        let (_, payload) = calls
            .iter()
            .find(|(method, _)| method == "screenshot")
            .unwrap();
        let out = payload.get("out").and_then(Value::as_str).unwrap();
        assert!(!Path::new(out).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn screenshot_errors_are_typed() {
        let dir = temp_dir("screenshot-errors");
        let renderer = FakeRenderer::new(sample_elements());
        *renderer.screenshot_error.lock().unwrap() = Some(TransportError::new(
            "PERMISSION_DENIED",
            "plugin agent-ui called /ui/render/r-gpui",
        ));
        let adapter = RpcUiAdapter::new(renderer, dir.clone());
        let error = adapter.screenshot().unwrap_err();
        assert_eq!(error.kind, AdapterErrorKind::PermissionDenied);

        let renderer = FakeRenderer::new(sample_elements());
        *renderer.write_screenshot.lock().unwrap() = false;
        let adapter = RpcUiAdapter::new(renderer, dir.clone());
        let error = adapter.screenshot().unwrap_err();
        assert_eq!(error.kind, AdapterErrorKind::Io);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn type_text_resolves_selectors_to_full_renderer_id_with_text_payload() {
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        adapter.type_text("banana.demo_fly", "hello").unwrap();
        adapter
            .type_text("#remote:agent-banana/banana.panel:banana.demo_fly", "hello")
            .unwrap();
        adapter
            .type_text(
                "id:remote:agent-banana/banana.panel:banana.demo_fly",
                "hello",
            )
            .unwrap();
        adapter.type_text("node:banana.demo_fly", "hello").unwrap();
        adapter
            .type_text("node_id:banana.demo_fly", "hello")
            .unwrap();
        adapter.type_text("label:Demo fly", "hello").unwrap();
        adapter.type_text("text:Demo fly", "hello").unwrap();

        let calls = adapter.transport.calls();
        let typed: Vec<_> = calls
            .iter()
            .filter(|(method, _)| method == "type_text")
            .collect();
        assert_eq!(typed.len(), 7);
        for (_, payload) in typed {
            assert_eq!(
                payload.get("id").and_then(Value::as_str),
                Some("remote:agent-banana/banana.panel:banana.demo_fly")
            );
            assert_eq!(payload.get("text").and_then(Value::as_str), Some("hello"));
        }
    }

    #[test]
    fn type_text_missing_disabled_and_ambiguous_targets_fail_before_rpc() {
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);

        let missing = adapter.type_text("banana.missing", "hello").unwrap_err();
        assert_eq!(missing.kind, AdapterErrorKind::ElementNotFound);

        let disabled = adapter.type_text("banana.cancel", "hello").unwrap_err();
        assert_eq!(disabled.kind, AdapterErrorKind::ElementDisabled);

        let empty = adapter.type_text("   ", "hello").unwrap_err();
        assert_eq!(empty.kind, AdapterErrorKind::InvalidRequest);

        let calls = adapter.transport.calls();
        assert!(calls.iter().all(|(method, _)| method != "type_text"));

        let renderer = FakeRenderer::new(vec![
            json!({"id": "remote:a/s:dup", "node_id": "dup", "label": "Same"}),
            json!({"id": "remote:b/s:dup", "node_id": "dup", "label": "Same"}),
        ]);
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        let ambiguous = adapter.type_text("label:Same", "hello").unwrap_err();
        assert_eq!(ambiguous.kind, AdapterErrorKind::AmbiguousElement);
        let ambiguous = adapter.type_text("dup", "hello").unwrap_err();
        assert_eq!(ambiguous.kind, AdapterErrorKind::AmbiguousElement);
        let calls = adapter.transport.calls();
        assert!(calls.iter().all(|(method, _)| method != "type_text"));
    }

    #[test]
    fn type_text_success_returns_ok_and_ok_false_is_a_renderer_error() {
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        adapter.type_text("banana.demo_fly", "hello").unwrap();

        let calls = adapter.transport.calls();
        let (_, payload) = calls
            .iter()
            .find(|(method, _)| method == "type_text")
            .unwrap();
        assert_eq!(
            payload.get("id").and_then(Value::as_str),
            Some("remote:agent-banana/banana.panel:banana.demo_fly")
        );
        assert_eq!(payload.get("text").and_then(Value::as_str), Some("hello"));

        let renderer = FakeRenderer::new(sample_elements());
        *renderer.type_text_failure.lock().unwrap() = Some("widget rejected input".into());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        let error = adapter.type_text("banana.demo_fly", "hello").unwrap_err();
        assert_eq!(error.kind, AdapterErrorKind::RendererError);
        assert!(error.message.contains("type_text failed"));
        assert!(error.message.contains("widget rejected input"));
    }

    #[test]
    fn type_text_rpc_errors_map_to_typed_adapter_errors() {
        for (transport_error, expected) in [
            (
                TransportError::new("ELEMENT_NOT_EDITABLE", "element is not editable: x"),
                AdapterErrorKind::ElementNotEditable,
            ),
            (
                TransportError::new("ELEMENT_NOT_FOUND", "unknown element: x"),
                AdapterErrorKind::ElementNotFound,
            ),
            (
                TransportError::new("ELEMENT_DISABLED", "element is disabled: x"),
                AdapterErrorKind::ElementDisabled,
            ),
            (
                TransportError::new("BAD_REQUEST", "type_text requires a non-empty element id"),
                AdapterErrorKind::InvalidRequest,
            ),
            (
                TransportError::new("UNSUPPORTED", "text input is not supported"),
                AdapterErrorKind::Unsupported,
            ),
            (
                TransportError::new("TIMEOUT", "timed out waiting for UI thread"),
                AdapterErrorKind::Timeout,
            ),
            (
                TransportError::new("UNAVAILABLE", "embedded UI not started"),
                AdapterErrorKind::RendererUnavailable,
            ),
            (
                TransportError::new(
                    "PERMISSION_DENIED",
                    "plugin agent-ui called /ui/render/r-gpui",
                ),
                AdapterErrorKind::PermissionDenied,
            ),
        ] {
            let renderer = FakeRenderer::new(sample_elements());
            *renderer.type_text_error.lock().unwrap() = Some(transport_error);
            let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
            let error = adapter.type_text("banana.demo_fly", "hello").unwrap_err();
            assert_eq!(
                error.kind, expected,
                "unexpected mapping: {}",
                error.message
            );
        }
    }

    #[test]
    fn scroll_and_drag_validate_target_then_fail_unsupported_without_rpc() {
        let renderer = FakeRenderer::new(sample_elements());
        let adapter = RpcUiAdapter::with_default_screenshot_dir(renderer);
        adapter.type_text("banana.demo_fly", "hello").unwrap();
        let before = adapter.transport.calls().len();

        let missing = adapter
            .scroll(Some("banana.missing"), Rect::new(0.0, -120.0, 0.0, 0.0))
            .unwrap_err();
        assert_eq!(missing.kind, AdapterErrorKind::ElementNotFound);

        let scroll_error = adapter
            .scroll(Some("banana.demo_fly"), Rect::new(0.0, -120.0, 0.0, 0.0))
            .unwrap_err();
        assert_eq!(scroll_error.kind, AdapterErrorKind::Unsupported);
        assert!(scroll_error.message.contains("scroll"));
        assert!(scroll_error.message.contains("/ui/render/r-gpui"));
        let viewport_error = adapter
            .scroll(None, Rect::new(0.0, -120.0, 0.0, 0.0))
            .unwrap_err();
        assert_eq!(viewport_error.kind, AdapterErrorKind::Unsupported);

        let drag_error = adapter
            .drag("banana.demo_fly", Rect::new(10.0, 20.0, 0.0, 0.0))
            .unwrap_err();
        assert_eq!(drag_error.kind, AdapterErrorKind::Unsupported);

        let calls = adapter.transport.calls();
        assert!(calls
            .iter()
            .all(|(method, _)| method == "elements" || method == "type_text"));
        assert!(
            calls
                .iter()
                .filter(|(method, _)| method == "type_text")
                .count()
                == 1
        );
        assert!(calls.iter().all(|(method, _)| method != "scroll"));
        assert!(calls.iter().all(|(method, _)| method != "drag"));
        assert!(calls.len() >= before);
    }
}
