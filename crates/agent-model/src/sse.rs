use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::error::{map_io_error, ProviderError, ProviderErrorCode};
use crate::types::CancelToken;

/// One Server-Sent Events frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Incremental SSE parser tolerant of chunk boundaries, CRLF and comments.
#[derive(Debug, Default)]
pub struct SseParser {
    pending: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    first_line: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            event: None,
            data: Vec::new(),
            first_line: true,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut line = self.pending.drain(..=position).collect::<Vec<_>>();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.process_line(&line, &mut events);
        }
        events
    }

    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.pending.is_empty() {
            let mut line = std::mem::take(&mut self.pending);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            self.process_line(&line, &mut events);
        }
        if let Some(event) = self.dispatch() {
            events.push(event);
        }
        events
    }

    fn process_line(&mut self, line: &str, events: &mut Vec<SseEvent>) {
        let line = if self.first_line {
            self.first_line = false;
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        if line.is_empty() {
            if let Some(event) = self.dispatch() {
                events.push(event);
            }
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.find(':') {
            Some(index) => {
                let value = &line[index + 1..];
                let value = value.strip_prefix(' ').unwrap_or(value);
                (&line[..index], value)
            }
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let data = std::mem::take(&mut self.data);
        let event = self.event.take();
        if data.is_empty() && event.is_none() {
            return None;
        }
        Some(SseEvent {
            event,
            data: data.join("\n"),
        })
    }
}

/// Read SSE events from a blocking reader with cooperative cancellation.
pub(crate) fn read_sse_events(
    reader: &mut dyn Read,
    cancel: &CancelToken,
    provider: &str,
    mut on_event: impl FnMut(SseEvent) -> Result<(), ProviderError>,
) -> Result<(), ProviderError> {
    let mut parser = SseParser::new();
    let mut buffer = [0u8; 4096];
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(provider));
        }
        match reader.read(&mut buffer) {
            Ok(0) => {
                for event in parser.finish() {
                    if cancel.is_cancelled() {
                        return Err(ProviderError::cancelled().with_provider(provider));
                    }
                    on_event(event)?;
                    if cancel.is_cancelled() {
                        return Err(ProviderError::cancelled().with_provider(provider));
                    }
                }
                return Ok(());
            }
            Ok(read) => {
                for event in parser.push(&buffer[..read]) {
                    if cancel.is_cancelled() {
                        return Err(ProviderError::cancelled().with_provider(provider));
                    }
                    on_event(event)?;
                    if cancel.is_cancelled() {
                        return Err(ProviderError::cancelled().with_provider(provider));
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(map_io_error(&error, Some(cancel), provider)),
        }
    }
}

/// Read a provider stream as JSON frames (Anthropic-style event names are optional).
pub(crate) fn parse_sse_json(
    event: &SseEvent,
    provider: &str,
) -> Result<Option<serde_json::Value>, ProviderError> {
    let data = event.data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    serde_json::from_str::<serde_json::Value>(data)
        .map(Some)
        .map_err(|error| {
            ProviderError::new(
                ProviderErrorCode::MalformedResponse,
                format!(
                    "invalid SSE JSON: {error}; data={}",
                    crate::error::truncate_text(data, 200)
                ),
            )
            .with_provider(provider)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_handles_chunk_boundaries_crlf_comments_and_multiline_data() {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        events.extend(parser.push(b": keepalive\r\nevent: message_sta"));
        events.extend(parser.push(b"rt\r\ndata: {\"type\":\"message_start\"}\r\n\r\n"));
        events.extend(parser.push(b"data: line1\ndata: line2\n\n"));
        events.extend(parser.finish());
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("message_start"));
        assert_eq!(events[0].data, "{\"type\":\"message_start\"}");
        assert_eq!(events[1].event, None);
        assert_eq!(events[1].data, "line1\nline2");
    }

    #[test]
    fn parser_flushes_unterminated_event_on_finish() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"data: tail").is_empty());
        let events = parser.finish();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "tail");
    }

    #[test]
    fn read_sse_events_stops_when_cancelled() {
        let cancel = CancelToken::new();
        let data = b"data: one\n\ndata: two\n\n".to_vec();
        let mut reader = std::io::Cursor::new(data);
        let mut seen = Vec::new();
        let result = read_sse_events(&mut reader, &cancel, "test", |event| {
            seen.push(event.data);
            cancel.cancel();
            Ok(())
        });
        assert_eq!(result.unwrap_err().code, ProviderErrorCode::Cancelled);
        assert_eq!(seen, vec!["one".to_string()]);
    }
}
