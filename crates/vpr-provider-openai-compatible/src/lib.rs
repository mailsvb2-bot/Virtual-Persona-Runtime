use std::sync::Arc;
use std::time::Duration;

use reqwest::Response;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use vpr_integration::{
    CancellableProviderHttp, CancellationProbe, GeneratedTextSink, LlmPort, LlmRequest,
    LlmTextStream, MAX_PROVIDER_BINARY_BODY_BYTES, MAX_PROVIDER_STREAM_LINE_BYTES,
    ProviderDescriptor, ProviderError, ProviderErrorKind, UsageEvidence, UsageUnit,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

pub struct OpenAiCompatibleConfig {
    provider_name: String,
    endpoint: String,
    api_key: String,
    model: String,
    timeout: Duration,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
    thinking: Option<ThinkingConfig>,
    project_id: Option<String>,
    include_stream_usage: bool,
    auth_scheme: AuthScheme,
    project_header: ProjectHeader,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectHeader {
    OpenAiProject,
    XFolderId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthScheme {
    Bearer,
    ApiKey,
}

impl OpenAiCompatibleConfig {
    #[must_use]
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            provider_name: "openai-compatible".to_owned(),
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            model: model.into(),
            timeout: DEFAULT_TIMEOUT,
            max_tokens: None,
            reasoning_effort: None,
            thinking: None,
            project_id: None,
            include_stream_usage: true,
            auth_scheme: AuthScheme::Bearer,
            project_header: ProjectHeader::OpenAiProject,
        }
    }

    #[must_use]
    pub fn with_provider_name(mut self, provider_name: impl Into<String>) -> Self {
        let provider_name = provider_name.into();
        if !provider_name.trim().is_empty() {
            self.provider_name = provider_name;
        }
        self
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        if max_tokens > 0 {
            self.max_tokens = Some(max_tokens);
        }
        self
    }

    #[must_use]
    pub fn with_reasoning_effort(mut self, reasoning_effort: impl Into<String>) -> Self {
        let reasoning_effort = reasoning_effort.into();
        if !reasoning_effort.trim().is_empty() {
            self.reasoning_effort = Some(reasoning_effort);
        }
        self
    }

    #[must_use]
    pub const fn with_thinking_disabled(mut self) -> Self {
        self.thinking = Some(ThinkingConfig { r#type: "disabled" });
        self
    }

    #[must_use]
    pub const fn with_auth_scheme(mut self, scheme: AuthScheme) -> Self {
        self.auth_scheme = scheme;
        self
    }

    #[must_use]
    pub const fn with_project_header(mut self, header: ProjectHeader) -> Self {
        self.project_header = header;
        self
    }

    #[must_use]
    pub const fn with_stream_usage(mut self, enabled: bool) -> Self {
        self.include_stream_usage = enabled;
        self
    }

    /// Project IDs contain no credentials; reject malformed identifiers before HTTP.
    ///
    /// # Errors
    /// Returns an invalid-response error if the project ID is outside [a-z0-9]{1,64}.
    pub fn with_project_id(mut self, project_id: &str) -> Result<Self, ProviderError> {
        if project_id.is_empty()
            || project_id.len() > 64
            || !project_id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        {
            return Err(invalid_response());
        }
        self.project_id = Some(project_id.to_owned());
        Ok(self)
    }

    #[must_use]
    pub fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider: self.provider_name.clone(),
            model: self.model.clone(),
            representation: None,
        }
    }
}

pub struct OpenAiCompatibleLlm {
    http: Arc<CancellableProviderHttp>,
    config: OpenAiCompatibleConfig,
}

impl OpenAiCompatibleLlm {
    /// Builds an HTTPS-capable adapter without exposing the API key through Debug/accessors.
    ///
    /// # Errors
    /// Returns a typed provider configuration error if the HTTP client cannot be built.
    pub fn new(config: OpenAiCompatibleConfig) -> Result<Self, ProviderError> {
        validate_endpoint(&config.endpoint)?;
        let http = CancellableProviderHttp::new(config.timeout)?;
        Ok(Self {
            http: Arc::new(http),
            config,
        })
    }

    fn start_response(
        &self,
        request: &LlmRequest,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Response, ProviderError> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let mut messages = Vec::with_capacity(2);
        if let Some(instructions) = request.instructions.as_deref() {
            messages.push(ChatMessage {
                role: "system",
                content: instructions,
            });
        }
        messages.push(ChatMessage {
            role: "user",
            content: &request.user_input,
        });
        let financial_limit = cancellation.financial_dispatch_limit();
        if financial_limit.is_some_and(|limit| !request.fits_financial_input_limit(limit)) {
            return Err(invalid_response());
        }
        let max_tokens = match financial_limit {
            None => self.config.max_tokens,
            Some(vpr_integration::FinancialDispatchLimit::LlmTokens {
                maximum_output_tokens,
                ..
            }) if maximum_output_tokens > 0 && self.config.include_stream_usage => Some(
                self.config
                    .max_tokens
                    .unwrap_or(maximum_output_tokens)
                    .min(maximum_output_tokens),
            ),
            Some(_) => return Err(invalid_response()),
        };
        let body = ChatRequest {
            model: &self.config.model,
            messages,
            stream: true,
            stream_options: self.config.include_stream_usage.then_some(StreamOptions {
                include_usage: true,
            }),
            max_tokens,
            reasoning_effort: self.config.reasoning_effort.as_deref(),
            thinking: self.config.thinking,
        };
        let prefix = match self.config.auth_scheme {
            AuthScheme::Bearer => "Bearer",
            AuthScheme::ApiKey => "Api-Key",
        };
        let mut builder = self
            .http
            .post(&self.config.endpoint)
            .header(AUTHORIZATION, format!("{prefix} {}", self.config.api_key))
            .header(CONTENT_TYPE, "application/json");
        if let Some(project) = &self.config.project_id {
            let header = match self.config.project_header {
                ProjectHeader::OpenAiProject => "OpenAI-Project",
                ProjectHeader::XFolderId => "x-folder-id",
            };
            builder = builder.header(header, project);
        }
        // The shared RT0/RT1 transport owns abortable HTTP dispatch.
        self.http.send(builder.json(&body), cancellation)
    }

    fn execute(
        &self,
        request: &LlmRequest,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedTextSink,
    ) -> Result<UsageEvidence, ProviderError> {
        let response = self.start_response(request, cancellation)?;
        self.consume_response(response, cancellation, sink)
    }

    fn consume_response(
        &self,
        response: Response,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedTextSink,
    ) -> Result<UsageEvidence, ProviderError> {
        let mut stream = OpenAiTextStream::new(response, Arc::clone(&self.http))?;
        while let Some(chunk) = stream.next_chunk(cancellation)? {
            sink.push_generated_text(&chunk)?;
        }
        Ok(stream.usage())
    }
}

impl LlmPort for OpenAiCompatibleLlm {
    fn descriptor(&self) -> ProviderDescriptor {
        self.config.descriptor()
    }

    fn open_stream(
        &self,
        request: &LlmRequest,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Box<dyn LlmTextStream>, ProviderError> {
        let response = self.start_response(request, cancellation)?;
        Ok(Box::new(OpenAiTextStream::new(
            response,
            Arc::clone(&self.http),
        )?))
    }

    fn stream(
        &self,
        request: &LlmRequest,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedTextSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.execute(request, cancellation, sink)
    }
}

struct OpenAiTextStream {
    // Response is dropped immediately when a cancellation wins an async read.
    response: Option<Response>,
    http: Arc<CancellableProviderHttp>,
    // Only a partial SSE line is retained here (at most 256 KiB).
    pending: Vec<u8>,
    // A single bounded transport chunk can contain many valid SSE lines.
    // Process it incrementally instead of applying the line limit to the chunk.
    chunk: Vec<u8>,
    chunk_offset: usize,
    usage: UsageEvidence,
    completed: bool,
}

impl OpenAiTextStream {
    fn new(response: Response, http: Arc<CancellableProviderHttp>) -> Result<Self, ProviderError> {
        if !response.status().is_success() {
            return Err(map_status(response.status().as_u16()));
        }
        Ok(Self {
            response: Some(response),
            http,
            pending: Vec::new(),
            chunk: Vec::new(),
            chunk_offset: 0,
            usage: UsageEvidence::default(),
            completed: false,
        })
    }

    fn next_line(
        &mut self,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Option<String>, ProviderError> {
        loop {
            if cancellation.is_cancelled() {
                self.response.take();
                return Err(cancelled());
            }

            if self.chunk_offset < self.chunk.len() {
                let remaining = &self.chunk[self.chunk_offset..];
                let newline = remaining.iter().position(|byte| *byte == b'\n');
                let line_bytes = newline.unwrap_or(remaining.len());
                // A provider may coalesce thousands of small SSE events into
                // one network read. Limit only the current unterminated line.
                if self.pending.len().saturating_add(line_bytes) > MAX_PROVIDER_STREAM_LINE_BYTES {
                    self.response.take();
                    return Err(invalid_response());
                }
                self.pending.extend_from_slice(&remaining[..line_bytes]);
                self.chunk_offset += line_bytes + usize::from(newline.is_some());
                if newline.is_some() {
                    let mut line = std::mem::take(&mut self.pending);
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    return String::from_utf8(line)
                        .map(Some)
                        .map_err(|_| invalid_response());
                }
                self.chunk.clear();
                self.chunk_offset = 0;
                continue;
            }

            self.chunk.clear();
            self.chunk_offset = 0;
            let response = self.response.as_mut().ok_or_else(invalid_response)?;
            let next = self
                .http
                .chunk(response, cancellation, MAX_PROVIDER_BINARY_BODY_BYTES);
            if cancellation.is_cancelled() {
                self.response.take();
                return Err(cancelled());
            }
            match next {
                Ok(Some(bytes)) => {
                    // A transport chunk has a separate, larger hard cap. It is
                    // never mistaken for a single SSE event or accumulated
                    // together with an unbounded number of earlier chunks.
                    self.chunk = bytes;
                }
                Ok(None) => {
                    self.response.take();
                    if self.pending.is_empty() {
                        return Ok(None);
                    }
                    if self.pending.len() > MAX_PROVIDER_STREAM_LINE_BYTES {
                        return Err(invalid_response());
                    }
                    let mut line = std::mem::take(&mut self.pending);
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    return String::from_utf8(line)
                        .map(Some)
                        .map_err(|_| invalid_response());
                }
                Err(error) => {
                    self.response.take();
                    return Err(error);
                }
            }
        }
    }
}

impl LlmTextStream for OpenAiTextStream {
    fn next_chunk(
        &mut self,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Option<String>, ProviderError> {
        if self.completed {
            return Ok(None);
        }
        loop {
            if cancellation.is_cancelled() {
                return Err(cancelled());
            }
            let Some(line) = self.next_line(cancellation)? else {
                return Err(invalid_response());
            };
            let Some(payload) = line.strip_prefix("data:").map(str::trim_start) else {
                continue;
            };
            if payload == "[DONE]" {
                self.completed = true;
                return Ok(None);
            }
            let event: ChatChunk = serde_json::from_str(payload).map_err(|_| invalid_response())?;
            if let Some(event_usage) = event.usage {
                self.usage.input_units = event_usage.prompt_tokens;
                self.usage.input_unit = event_usage.prompt_tokens.map(|_| UsageUnit::Token);
                self.usage.output_units = event_usage.completion_tokens;
                self.usage.output_unit = event_usage.completion_tokens.map(|_| UsageUnit::Token);
            }
            let text: String = event
                .choices
                .into_iter()
                .filter_map(|choice| choice.delta.content)
                .filter(|content| !content.is_empty())
                .collect();
            if !text.is_empty() {
                return Ok(Some(text));
            }
        }
    }

    fn usage(&self) -> UsageEvidence {
        self.usage.clone()
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<ThinkingConfig>,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct ThinkingConfig {
    r#type: &'static str,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Deserialize)]
struct ChatChunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<ChatUsage>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Delta,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
}

#[derive(Deserialize)]
struct ChatUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
}

fn validate_endpoint(endpoint: &str) -> Result<(), ProviderError> {
    let url = reqwest::Url::parse(endpoint).map_err(|_| invalid_response())?;
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(ProviderError {
            kind: ProviderErrorKind::PolicyDenied,
            retryable: false,
        });
    }
    Ok(())
}

fn map_status(status: u16) -> ProviderError {
    match status {
        401 | 403 => ProviderError {
            kind: ProviderErrorKind::PolicyDenied,
            retryable: false,
        },
        408 => ProviderError {
            kind: ProviderErrorKind::Timeout,
            retryable: true,
        },
        429 => ProviderError {
            kind: ProviderErrorKind::RateLimited,
            retryable: true,
        },
        500..=599 => ProviderError {
            kind: ProviderErrorKind::Unavailable,
            retryable: true,
        },
        _ => invalid_response(),
    }
}

fn cancelled() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::Cancelled,
        retryable: false,
    }
}

fn invalid_response() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::InvalidResponse,
        retryable: false,
    }
}

#[cfg(test)]
mod tests;
