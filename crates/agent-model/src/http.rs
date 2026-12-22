use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

use ureq::Agent;

use crate::config::ProviderConfig;
use crate::error::{map_io_error, ProviderError, ProviderErrorCode};

/// A fully serialized HTTP request built by a protocol adapter.
#[derive(Clone, Debug)]
pub(crate) struct PreparedRequest {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) struct HttpRawResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) enum HttpStreamBody {
    Reader(Box<dyn Read>),
    Bytes(Vec<u8>),
}

pub(crate) struct HttpStreamResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: HttpStreamBody,
}

/// Blocking HTTP transport with phase timeouts and status-aware errors.
pub(crate) struct HttpTransport;

impl HttpTransport {
    pub(crate) fn send_complete(
        config: &ProviderConfig,
        request: &PreparedRequest,
    ) -> Result<HttpRawResponse, ProviderError> {
        let agent = build_agent(config, false);
        let mut builder = agent.post(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let response = builder
            .send(request.body.clone())
            .map_err(|error| map_ureq_error(error, config, None))?;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        let mut body = response.into_body();
        let bytes = body
            .read_to_vec()
            .map_err(|error| map_ureq_error(error, config, None))?;
        Ok(HttpRawResponse {
            status,
            headers,
            body: bytes,
        })
    }

    pub(crate) fn send_get(
        config: &ProviderConfig,
        url: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<HttpRawResponse, ProviderError> {
        let agent = build_agent(config, false);
        let mut builder = agent.get(url);
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let response = builder
            .call()
            .map_err(|error| map_ureq_error(error, config, None))?;
        let status = response.status().as_u16();
        let response_headers = collect_headers(response.headers());
        let mut body = response.into_body();
        let bytes = body
            .read_to_vec()
            .map_err(|error| map_ureq_error(error, config, None))?;
        Ok(HttpRawResponse {
            status,
            headers: response_headers,
            body: bytes,
        })
    }

    pub(crate) fn send_stream(
        config: &ProviderConfig,
        request: &PreparedRequest,
    ) -> Result<HttpStreamResponse, ProviderError> {
        let agent = build_agent(config, true);
        let mut builder = agent.post(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let response = builder
            .send(request.body.clone())
            .map_err(|error| map_ureq_error(error, config, None))?;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        if (200..300).contains(&status) {
            let body = response.into_body();
            let reader = body.into_reader();
            Ok(HttpStreamResponse {
                status,
                headers,
                body: HttpStreamBody::Reader(Box::new(reader)),
            })
        } else {
            let mut body = response.into_body();
            let bytes = body
                .read_to_vec()
                .map_err(|error| map_ureq_error(error, config, None))?;
            Ok(HttpStreamResponse {
                status,
                headers,
                body: HttpStreamBody::Bytes(bytes),
            })
        }
    }
}

fn build_agent(config: &ProviderConfig, streaming: bool) -> Agent {
    let mut builder = Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_millis(config.connect_timeout_ms)))
        .timeout_recv_response(Some(Duration::from_millis(config.timeout_ms)));
    if streaming {
        builder = builder
            .timeout_per_read(Some(Duration::from_millis(config.stream_idle_timeout_ms)))
            .timeout_global(None);
    } else {
        builder = builder.timeout_per_call(Some(Duration::from_millis(config.timeout_ms)));
    }
    let config = builder.build();
    let agent: Agent = config.into();
    agent
}

fn collect_headers(headers: &ureq::http::HeaderMap) -> BTreeMap<String, String> {
    let mut collected = BTreeMap::new();
    for (name, value) in headers.iter() {
        let value = value.to_str().unwrap_or("").trim().to_string();
        collected.insert(name.as_str().to_ascii_lowercase(), value);
    }
    collected
}

fn map_ureq_error(
    error: ureq::Error,
    config: &ProviderConfig,
    cancel: Option<&crate::types::CancelToken>,
) -> ProviderError {
    let provider = config.kind.as_str();
    if cancel.map(|token| token.is_cancelled()).unwrap_or(false) {
        return ProviderError::cancelled().with_provider(provider);
    }
    match error {
        ureq::Error::Timeout(_) => {
            ProviderError::new(ProviderErrorCode::Timeout, "request timed out")
                .with_provider(provider)
        }
        ureq::Error::Io(io_error) => map_io_error(&io_error, cancel, provider),
        ureq::Error::StatusCode(status) => ProviderError::new(
            ProviderErrorCode::HttpStatus,
            format!("HTTP status {status}"),
        )
        .with_status(status)
        .with_provider(provider),
        other => ProviderError::new(
            ProviderErrorCode::Transport,
            format!("HTTP transport error: {other}"),
        )
        .with_provider(provider),
    }
}
