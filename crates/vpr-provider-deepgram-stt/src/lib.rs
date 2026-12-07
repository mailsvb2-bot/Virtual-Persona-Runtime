use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::Deserialize;
use vpr_integration::{
    CancellableProviderHttp, CancellationProbe, MAX_PROVIDER_JSON_BODY_BYTES, ProviderDescriptor,
    ProviderError, ProviderErrorKind, SttAudioStream, SttPort, SttRequest, SttStreamRequest,
    Transcript, UsageEvidence, UsageUnit,
};

mod live;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

pub struct DeepgramSttConfig {
    pub(crate) endpoint: String,
    pub(crate) api_key: String,
    pub(crate) model: String,
    pub(crate) smart_format: bool,
    pub(crate) timeout: Duration,
}

impl DeepgramSttConfig {
    #[must_use]
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            model: model.into(),
            smart_format: true,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    #[must_use]
    pub const fn with_smart_format(mut self, smart_format: bool) -> Self {
        self.smart_format = smart_format;
        self
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider: "deepgram".to_owned(),
            model: self.model.clone(),
            representation: Some("speech-to-text".to_owned()),
        }
    }
}

pub struct DeepgramStt {
    http: CancellableProviderHttp,
    config: DeepgramSttConfig,
}

impl DeepgramStt {
    /// Builds a Deepgram pre-recorded STT adapter without exposing its credential.
    ///
    /// # Errors
    /// Returns a typed provider error when endpoint policy or client construction fails.
    pub fn new(config: DeepgramSttConfig) -> Result<Self, ProviderError> {
        validate_endpoint(&config.endpoint)?;
        let http = CancellableProviderHttp::new(config.timeout)?;
        Ok(Self { http, config })
    }
}

impl SttPort for DeepgramStt {
    fn descriptor(&self) -> ProviderDescriptor {
        self.config.descriptor()
    }

    fn open_stream(
        &self,
        request: &SttStreamRequest,
        cancellation: &dyn CancellationProbe,
    ) -> Result<Box<dyn SttAudioStream>, ProviderError> {
        live::open(&self.config, request, cancellation)
    }

    fn transcribe(
        &self,
        request: &SttRequest,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(Transcript, UsageEvidence), ProviderError> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if !request.audio.is_well_formed() {
            return Err(invalid_response());
        }
        let duration_millis = request
            .audio
            .duration_millis()
            .ok_or_else(invalid_response)?;
        if let Some(limit) = cancellation.financial_dispatch_limit() {
            if !matches!(
                limit,
                vpr_integration::FinancialDispatchLimit::SttAudioMillis(maximum)
                    if fits_audio_limit(
                        request.audio.pcm.len() as u64,
                        request.audio.sample_rate_hz,
                        request.audio.channels,
                        maximum,
                    )
            ) {
                return Err(invalid_response());
            }
        }
        let mut url = reqwest::Url::parse(&self.config.endpoint).map_err(|_| invalid_response())?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("model", &self.config.model);
            if let Some(operation_id) = cancellation.accounting_operation_id() {
                query.append_pair("tag", operation_id);
            }
            query.append_pair("encoding", "linear16");
            query.append_pair("sample_rate", &request.audio.sample_rate_hz.to_string());
            query.append_pair("channels", &request.audio.channels.to_string());
            query.append_pair(
                "smart_format",
                if self.config.smart_format {
                    "true"
                } else {
                    "false"
                },
            );
            if let Some(locale) = request
                .locale_hint
                .as_deref()
                .filter(|value| !value.is_empty())
                .map(normalize_deepgram_language)
            {
                query.append_pair("language", locale);
            }
        }
        let response = self.http.send(
            self.http
                .post(url)
                .header(AUTHORIZATION, format!("Token {}", self.config.api_key))
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(request.audio.pcm.clone()),
            cancellation,
        )?;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if !response.status().is_success() {
            return Err(map_status(response.status().as_u16()));
        }
        let body =
            self.http
                .read_bounded_body(response, MAX_PROVIDER_JSON_BODY_BYTES, cancellation)?;
        let payload: DeepgramResponse =
            serde_json::from_slice(&body).map_err(|_| invalid_response())?;
        let alternative = payload
            .results
            .channels
            .first()
            .and_then(|channel| channel.alternatives.first())
            .ok_or_else(invalid_response)?;
        if alternative.transcript.trim().is_empty() {
            return Err(invalid_response());
        }
        let locale = alternative
            .languages
            .first()
            .cloned()
            .or_else(|| request.locale_hint.clone())
            .unwrap_or_else(|| "und".to_owned());
        Ok((
            Transcript {
                text: alternative.transcript.clone(),
                locale,
            },
            UsageEvidence {
                input_units: Some(duration_millis),
                input_unit: Some(UsageUnit::AudioMillisecond),
                ..UsageEvidence::default()
            },
        ))
    }
}

#[derive(Deserialize)]
struct DeepgramResponse {
    results: DeepgramResults,
}

#[derive(Deserialize)]
struct DeepgramResults {
    channels: Vec<DeepgramChannel>,
}

#[derive(Deserialize)]
struct DeepgramChannel {
    alternatives: Vec<DeepgramAlternative>,
}

#[derive(Deserialize)]
struct DeepgramAlternative {
    transcript: String,
    #[serde(default)]
    languages: Vec<String>,
}

// Compare exact PCM duration without rounding down, and restrict to mono
// because multichannel pricing may exceed the attested duration ceiling.
fn fits_audio_limit(bytes: u64, rate: u32, channels: u16, maximum: u64) -> bool {
    channels == 1
        && rate > 0
        && maximum > 0
        && u128::from(bytes) * 1_000 <= u128::from(rate) * 2 * u128::from(maximum)
}

fn normalize_deepgram_language(locale: &str) -> &str {
    if locale.eq_ignore_ascii_case("ru-RU") {
        "ru"
    } else {
        locale
    }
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
            kind: ProviderErrorKind::AuthenticationDenied,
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
