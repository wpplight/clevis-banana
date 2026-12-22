use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::anthropic::AnthropicAdapter;
use crate::config::{ProviderConfig, ProviderKind, SecretString};
use crate::egress::{EgressGateway, EgressPolicyInfo, EgressStore};
use crate::error::{collect_sensitive_header_values, sanitize_error, ProviderError};
use crate::gemini::GeminiAdapter;
use crate::http::{
    HttpRawResponse, HttpStreamBody, HttpStreamResponse, HttpTransport, PreparedRequest,
};
use crate::mock::MockProvider;
use crate::openai::OpenAiAdapter;
use crate::openai_responses::OpenAiResponsesAdapter;
use crate::types::{CancelToken, ChatRequest, ChatResponse, StreamEvent};

/// Provider-neutral blocking chat provider abstraction.
pub trait ChatProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    fn egress_info(&self) -> Option<EgressPolicyInfo> {
        None
    }

    fn ensure_ready(&self) -> Result<(), ProviderError> {
        Ok(())
    }

    fn complete(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
    ) -> Result<ChatResponse, ProviderError>;

    fn stream(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamEvent) -> Result<(), ProviderError>,
    ) -> Result<ChatResponse, ProviderError>;
}

pub(crate) trait WireAdapter: Send + Sync {
    fn build_request(
        &self,
        config: &ProviderConfig,
        request: &ChatRequest,
        stream: bool,
        api_key: Option<&SecretString>,
    ) -> Result<PreparedRequest, ProviderError>;

    fn parse_response(&self, raw: HttpRawResponse) -> Result<ChatResponse, ProviderError>;

    fn parse_stream(
        &self,
        response: HttpStreamResponse,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamEvent) -> Result<(), ProviderError>,
    ) -> Result<ChatResponse, ProviderError>;

    fn parse_error(
        &self,
        status: u16,
        headers: &BTreeMap<String, String>,
        body: &[u8],
    ) -> ProviderError;
}

/// HTTP-backed provider shared by all wire adapters.
pub struct HttpProvider {
    config: ProviderConfig,
    adapter: Box<dyn WireAdapter>,
    egress: EgressGateway,
}

impl HttpProvider {
    pub fn new(config: ProviderConfig) -> Result<Self, ProviderError> {
        Self::new_with_store(config, None)
    }

    pub fn new_with_store(
        config: ProviderConfig,
        store: Option<Arc<dyn EgressStore>>,
    ) -> Result<Self, ProviderError> {
        config.validate()?;
        let egress = EgressGateway::new(&config.egress, store)?;
        let adapter: Box<dyn WireAdapter> = match config.kind {
            ProviderKind::OpenAiChatCompletions => Box::new(OpenAiAdapter),
            ProviderKind::OpenAiResponses => Box::new(OpenAiResponsesAdapter),
            ProviderKind::AnthropicMessages => Box::new(AnthropicAdapter),
            ProviderKind::GoogleGemini => Box::new(GeminiAdapter),
            ProviderKind::Mock => {
                return Err(ProviderError::invalid_config(
                    "mock provider does not use the HTTP transport",
                ))
            }
        };
        Ok(Self {
            config,
            adapter,
            egress,
        })
    }

    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }

    fn base_secrets(&self, request: &ChatRequest) -> Vec<String> {
        let mut secrets = collect_sensitive_header_values(&self.config.headers);
        secrets.extend(collect_sensitive_header_values(&request.headers));
        secrets
    }

    fn retry_after_failure(
        &self,
        error: &ProviderError,
        attempt: &mut u32,
        cancel: &CancelToken,
        provider: &str,
        secrets: &[String],
    ) -> Result<bool, ProviderError> {
        if !error.is_retryable() || *attempt >= self.config.retry.max_retries {
            return Ok(false);
        }
        let delay = self.config.retry.delay_for(*attempt, error.retry_after_ms);
        *attempt += 1;
        sleep_with_cancel(delay, cancel, provider)
            .map_err(|error| sanitize_error(error, secrets))?;
        Ok(true)
    }
}

impl ChatProvider for HttpProvider {
    fn kind(&self) -> ProviderKind {
        self.config.kind
    }

    fn egress_info(&self) -> Option<EgressPolicyInfo> {
        self.egress.policy_info()
    }

    fn ensure_ready(&self) -> Result<(), ProviderError> {
        self.egress.ensure_ready()
    }

    fn complete(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
    ) -> Result<ChatResponse, ProviderError> {
        let provider = self.config.kind.as_str();
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(provider));
        }
        let mut secrets = self.base_secrets(request);
        let api_key = self
            .config
            .resolve_api_key()
            .map_err(|error| sanitize_error(error.with_provider(provider), &secrets))?;
        if let Some(key) = &api_key {
            if !key.is_empty() {
                secrets.push(key.expose().to_string());
            }
        }
        let mut prepared = self
            .adapter
            .build_request(&self.config, request, false, api_key.as_ref())
            .map_err(|error| sanitize_error(error.with_provider(provider), &secrets))?;
        self.egress
            .apply_to_prepared_request(&mut prepared)
            .map_err(|error| sanitize_error(error.with_provider(provider), &secrets))?;
        let mut attempt = 0u32;
        loop {
            if cancel.is_cancelled() {
                return Err(ProviderError::cancelled().with_provider(provider));
            }
            let error = match HttpTransport::send_complete(&self.config, &prepared) {
                Ok(raw) if (200..300).contains(&raw.status) => {
                    match self.adapter.parse_response(raw) {
                        Ok(response) => return Ok(response),
                        Err(error) => sanitize_error(error.with_provider(provider), &secrets),
                    }
                }
                Ok(raw) => sanitize_error(
                    self.adapter
                        .parse_error(raw.status, &raw.headers, &raw.body),
                    &secrets,
                ),
                Err(error) => sanitize_error(error.with_provider(provider), &secrets),
            };
            if self.retry_after_failure(&error, &mut attempt, cancel, provider, &secrets)? {
                continue;
            }
            return Err(error);
        }
    }

    fn stream(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(StreamEvent) -> Result<(), ProviderError>,
    ) -> Result<ChatResponse, ProviderError> {
        let provider = self.config.kind.as_str();
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(provider));
        }
        let mut secrets = self.base_secrets(request);
        let api_key = self
            .config
            .resolve_api_key()
            .map_err(|error| sanitize_error(error.with_provider(provider), &secrets))?;
        if let Some(key) = &api_key {
            if !key.is_empty() {
                secrets.push(key.expose().to_string());
            }
        }
        let mut prepared = self
            .adapter
            .build_request(&self.config, request, true, api_key.as_ref())
            .map_err(|error| sanitize_error(error.with_provider(provider), &secrets))?;
        self.egress
            .apply_to_prepared_request(&mut prepared)
            .map_err(|error| sanitize_error(error.with_provider(provider), &secrets))?;
        let mut attempt = 0u32;
        let mut emitted = false;
        loop {
            if cancel.is_cancelled() {
                return Err(ProviderError::cancelled().with_provider(provider));
            }
            let response = match HttpTransport::send_stream(&self.config, &prepared) {
                Ok(response) => response,
                Err(error) => {
                    let error = sanitize_error(error.with_provider(provider), &secrets);
                    if !emitted
                        && self.retry_after_failure(
                            &error,
                            &mut attempt,
                            cancel,
                            provider,
                            &secrets,
                        )?
                    {
                        continue;
                    }
                    return Err(error);
                }
            };
            let HttpStreamResponse {
                status,
                headers,
                body,
            } = response;
            if !(200..300).contains(&status) {
                let bytes = match body {
                    HttpStreamBody::Bytes(bytes) => bytes,
                    HttpStreamBody::Reader(_) => Vec::new(),
                };
                let error =
                    sanitize_error(self.adapter.parse_error(status, &headers, &bytes), &secrets);
                if !emitted
                    && self.retry_after_failure(&error, &mut attempt, cancel, provider, &secrets)?
                {
                    continue;
                }
                return Err(error);
            }
            let response = HttpStreamResponse {
                status,
                headers,
                body,
            };
            let outcome = {
                let mut forward = |event: StreamEvent| -> Result<(), ProviderError> {
                    if !matches!(event, StreamEvent::Finish { .. }) {
                        emitted = true;
                    }
                    sink(event)
                };
                self.adapter.parse_stream(response, cancel, &mut forward)
            };
            match outcome {
                Ok(response) => return Ok(response),
                Err(error) => {
                    let error = sanitize_error(error.with_provider(provider), &secrets);
                    if !emitted
                        && self.retry_after_failure(
                            &error,
                            &mut attempt,
                            cancel,
                            provider,
                            &secrets,
                        )?
                    {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }
}

/// Build the provider matching a configuration route.
pub fn build_provider(config: &ProviderConfig) -> Result<Arc<dyn ChatProvider>, ProviderError> {
    build_provider_with_store(config, None)
}

/// Build a provider with the persistent egress store used when `egress.enabled` is true.
pub fn build_provider_with_store(
    config: &ProviderConfig,
    store: Option<Arc<dyn EgressStore>>,
) -> Result<Arc<dyn ChatProvider>, ProviderError> {
    match config.kind {
        ProviderKind::Mock => Ok(Arc::new(MockProvider)),
        _ => Ok(Arc::new(HttpProvider::new_with_store(
            config.clone(),
            store,
        )?)),
    }
}

fn sleep_with_cancel(
    delay: Duration,
    cancel: &CancelToken,
    provider: &str,
) -> Result<(), ProviderError> {
    if delay.is_zero() {
        return if cancel.is_cancelled() {
            Err(ProviderError::cancelled().with_provider(provider))
        } else {
            Ok(())
        };
    }
    let start = Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::cancelled().with_provider(provider));
        }
        let elapsed = start.elapsed();
        if elapsed >= delay {
            return Ok(());
        }
        let remaining = delay - elapsed;
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}
