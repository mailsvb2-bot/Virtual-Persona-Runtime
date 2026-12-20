use std::time::Duration;

use reqwest::Response;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::Serialize;
use vpr_integration::{
    CancellableProviderHttp, CancellationProbe, GeneratedAudioSink, MAX_PROVIDER_BINARY_BODY_BYTES,
    PcmSampleFormat, ProviderDescriptor, ProviderError, ProviderErrorKind, TtsPort, TtsRequest,
    UsageEvidence, UsageUnit,
};

mod wav;
#[cfg(test)]
use wav::decode_pcm_wav;
use wav::decode_provider_wav;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Playback clock accepted from any speech provider, for WAV and raw PCM alike.
/// An unbounded header value would silently scale the audio duration that is
/// recorded as billing evidence and used as the playback clock.
const SPEECH_SAMPLE_RATE_RANGE_HZ: std::ops::RangeInclusive<u32> = 8_000..=48_000;
const OFFICIAL_SPEECH_SAMPLE_RATE_HZ: u32 = 24_000;

pub struct OpenAiSpeechConfig {
    endpoint: String,
    api_key: String,
    provider_name: String,
    model: String,
    voice: String,
    timeout: Duration,
    stream_pcm: bool,
}

impl OpenAiSpeechConfig {
    #[must_use]
    pub fn new(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        voice: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into(),
            api_key: api_key.into(),
            provider_name: "openai-speech".to_owned(),
            model: model.into(),
            voice: voice.into(),
            timeout: DEFAULT_TIMEOUT,
            stream_pcm: false,
        }
    }

    /// Preserve the actual selected provider identity over a compatible HTTP wire protocol.
    #[must_use]
    pub fn with_provider_name(mut self, name: impl Into<String>) -> Self {
        self.provider_name = name.into();
        self
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Enable raw PCM streaming for the trusted Piper bridge or official Speech API.
    #[must_use]
    pub const fn with_stream_pcm(mut self, enabled: bool) -> Self {
        self.stream_pcm = enabled;
        self
    }

    #[must_use]
    pub fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider: self.provider_name.clone(),
            model: self.model.clone(),
            representation: Some(self.voice.clone()),
        }
    }
}

const OPENAI_API_HOST: &str = "api.openai.com";

fn official_speech_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(OPENAI_API_HOST)
        && url.port_or_known_default() == Some(443)
        && url.path() == "/v1/audio/speech"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Configuration error for an incompatible model or endpoint at the official service.
/// Compatible bridges on other hosts keep their existing model names and wire format.
#[must_use]
pub fn speech_transport_error(provider: &str, endpoint: &str, model: &str) -> Option<&'static str> {
    let url = reqwest::Url::parse(endpoint).ok()?;
    if provider != "openai-speech"
        || url
            .host_str()
            .is_none_or(|host| host.trim_end_matches('.') != OPENAI_API_HOST)
    {
        return None;
    }
    let model = model.trim();
    if model.starts_with("gpt-realtime") || model.starts_with("gpt-4o-realtime-preview") {
        return Some(
            "OpenAI Realtime models require the Realtime API; the Speech HTTP adapter cannot start this voice",
        );
    }
    (!official_speech_url(&url)).then_some(
        "The OpenAI Speech HTTP adapter requires https://api.openai.com/v1/audio/speech without URL credentials, query or fragment",
    )
}

pub struct OpenAiSpeechTts {
    client: CancellableProviderHttp,
    config: OpenAiSpeechConfig,
    official_speech: bool,
}

impl OpenAiSpeechTts {
    /// Builds an `OpenAI` Speech adapter without exposing its credential.
    ///
    /// # Errors
    /// Returns a typed provider error when endpoint policy or client construction fails.
    pub fn new(config: OpenAiSpeechConfig) -> Result<Self, ProviderError> {
        validate_endpoint(&config.endpoint)?;
        if speech_transport_error(&config.provider_name, &config.endpoint, &config.model).is_some()
        {
            return Err(invalid_response());
        }
        let official_speech = config.provider_name == "openai-speech"
            && reqwest::Url::parse(&config.endpoint).is_ok_and(|url| official_speech_url(&url));
        if config.stream_pcm
            && !((config.provider_name == "piper" && is_loopback_endpoint(&config.endpoint))
                || official_speech)
        {
            return Err(invalid_response());
        }
        if config.provider_name.trim().is_empty()
            || config.model.trim().is_empty()
            || config.voice.trim().is_empty()
        {
            return Err(invalid_response());
        }
        let client = CancellableProviderHttp::new(config.timeout)?;
        Ok(Self {
            client,
            config,
            official_speech,
        })
    }
}

impl TtsPort for OpenAiSpeechTts {
    fn descriptor(&self) -> ProviderDescriptor {
        self.config.descriptor()
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.synthesize_inner(
            request,
            vpr_integration::SpeechPerformance::default(),
            None,
            cancellation,
            sink,
        )
    }

    fn synthesize_with_pace(
        &self,
        request: &TtsRequest,
        pace: vpr_integration::SpeechPace,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.synthesize_inner(
            request,
            vpr_integration::SpeechPerformance {
                pace: Some(pace),
                expression: None,
            },
            None,
            cancellation,
            sink,
        )
    }

    fn synthesize_with_performance(
        &self,
        request: &TtsRequest,
        performance: vpr_integration::SpeechPerformance,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.synthesize_inner(request, performance, None, cancellation, sink)
    }

    fn synthesize_with_intent(
        &self,
        request: &TtsRequest,
        performance: vpr_integration::SpeechPerformance,
        intent: Option<vpr_integration::SpeechIntent>,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.synthesize_inner(request, performance, intent, cancellation, sink)
    }
}

impl OpenAiSpeechTts {
    fn speech_request<'a>(
        &'a self,
        request: &'a TtsRequest,
        performance: vpr_integration::SpeechPerformance,
        intent: Option<vpr_integration::SpeechIntent>,
    ) -> SpeechRequest<'a> {
        let contour = vpr_integration::PhraseContour::from_text(&request.text);
        SpeechRequest {
            model: &self.config.model,
            input: &request.text,
            voice: &self.config.voice,
            response_format: if self.config.stream_pcm { "pcm" } else { "wav" },
            speed: if self.official_speech
                || (is_loopback_endpoint(&self.config.endpoint)
                    && matches!(
                        self.config.provider_name.as_str(),
                        "metrotrance-qwen" | "metrotrance-chatterbox" | "metrotrance-qwen-preset"
                    ))
            {
                performance
                    .pace
                    .map(vpr_integration::SpeechPace::multiplier)
            } else {
                None
            },
            expression: if is_loopback_endpoint(&self.config.endpoint)
                && matches!(
                    self.config.provider_name.as_str(),
                    "metrotrance-qwen" | "metrotrance-chatterbox"
                ) {
                performance
                    .expression
                    .map(vpr_integration::SpeechExpression::wire_name)
            } else {
                None
            },
            contour: if performance.expression.is_some()
                && is_loopback_endpoint(&self.config.endpoint)
                && matches!(
                    self.config.provider_name.as_str(),
                    "metrotrance-qwen" | "metrotrance-chatterbox"
                ) {
                Some(contour.wire_name())
            } else {
                None
            },
            intent: if performance.expression.is_some()
                && is_loopback_endpoint(&self.config.endpoint)
                && matches!(
                    self.config.provider_name.as_str(),
                    "metrotrance-qwen" | "metrotrance-chatterbox"
                ) {
                intent.map(vpr_integration::SpeechIntent::wire_name)
            } else {
                None
            },
            instructions: if self.official_speech
                && supports_delivery_instructions(&self.config.model)
            {
                if performance.expression.is_some() || intent.is_some() {
                    let mut instructions = String::new();
                    if let Some(expression) = performance.expression {
                        instructions.push_str(expression.instruction());
                        instructions.push(' ');
                    }
                    instructions.push_str(contour.instruction());
                    if let Some(intent) = intent {
                        instructions.push(' ');
                        instructions.push_str(intent.instruction());
                    }
                    Some(instructions)
                } else {
                    None
                }
            } else {
                None
            },
        }
    }

    fn synthesize_inner(
        &self,
        request: &TtsRequest,
        performance: vpr_integration::SpeechPerformance,
        intent: Option<vpr_integration::SpeechIntent>,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if let Some(limit) = cancellation.financial_dispatch_limit() {
            if !matches!(
                limit,
                vpr_integration::FinancialDispatchLimit::TextCharacters(maximum)
                    if u64::try_from(request.text.chars().count()).is_ok_and(|count| count <= maximum)
            ) {
                return Err(invalid_response());
            }
        }
        if request.text.trim().is_empty() {
            return Err(invalid_response());
        }
        let body = self.speech_request(request, performance, intent);
        let provider_request = self
            .client
            .post(&self.config.endpoint)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.api_key))
            .header(CONTENT_TYPE, "application/json")
            .json(&body);
        let response = self.client.send(provider_request, cancellation)?;
        if !response.status().is_success() {
            if self.config.stream_pcm {
                eprintln!(
                    "VPR {} stage=http_status failed status={}",
                    self.config.provider_name,
                    response.status().as_u16()
                );
            }
            return Err(map_status(response.status().as_u16()));
        }
        if self.config.stream_pcm {
            let mut usage = stream_pcm_body(
                &self.client,
                response,
                cancellation,
                sink,
                request.text.chars().count(),
                self.official_speech,
            )?;
            if self.config.provider_name == "piper" {
                usage.provider_charge_microunits = Some(0);
            }
            return Ok(usage);
        }
        let wav = read_body(&self.client, response, cancellation)?;
        let audio = decode_provider_wav(&wav, self.official_speech)?;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        sink.push_generated_audio(
            &audio.pcm,
            audio.sample_rate_hz,
            audio.channels,
            audio.sample_format,
        )?;
        let input_chars = u64::try_from(request.text.chars().count()).unwrap_or(u64::MAX);
        let output_millis = audio.duration_millis().ok_or_else(invalid_response)?;
        Ok(UsageEvidence {
            input_units: Some(input_chars),
            input_unit: Some(UsageUnit::TextCharacter),
            output_units: Some(output_millis),
            output_unit: Some(UsageUnit::AudioMillisecond),
            provider_charge_microunits: (self.config.provider_name == "windows-sapi"
                && is_loopback_endpoint(&self.config.endpoint))
            .then_some(0),
            ..UsageEvidence::default()
        })
    }
}

#[derive(Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    response_format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expression: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contour: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    intent: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
}

fn read_body(
    client: &CancellableProviderHttp,
    response: Response,
    cancellation: &dyn CancellationProbe,
) -> Result<Vec<u8>, ProviderError> {
    let output =
        client.read_bounded_body(response, MAX_PROVIDER_BINARY_BODY_BYTES, cancellation)?;
    if output.is_empty() {
        return Err(invalid_response());
    }
    Ok(output)
}

fn stream_pcm_body(
    client: &CancellableProviderHttp,
    mut response: Response,
    cancellation: &dyn CancellationProbe,
    sink: &mut dyn GeneratedAudioSink,
    text_chars: usize,
    official_speech: bool,
) -> Result<UsageEvidence, ProviderError> {
    let provider = if official_speech {
        "OpenAI Speech"
    } else {
        "Piper"
    };
    let sample_rate_hz = if official_speech {
        OFFICIAL_SPEECH_SAMPLE_RATE_HZ
    } else {
        response
            .headers()
            .get("x-vpr-sample-rate")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|rate| SPEECH_SAMPLE_RATE_RANGE_HZ.contains(rate))
            .ok_or_else(|| {
                eprintln!("VPR {provider} stage=pcm_headers failed reason=sample_rate");
                invalid_response()
            })?
    };
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok());
    if content_type != Some("application/octet-stream")
        && !(official_speech && content_type == Some("audio/pcm"))
    {
        eprintln!("VPR {provider} stage=pcm_headers failed reason=content_type");
        return Err(invalid_response());
    }
    let mut total = 0_usize;
    let mut pending_byte = None;
    loop {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let Some(bytes) =
            client.chunk(&mut response, cancellation, MAX_PROVIDER_BINARY_BODY_BYTES)?
        else {
            break;
        };
        let size = bytes.len();
        total = total
            .checked_add(size)
            .filter(|count| *count <= MAX_PROVIDER_BINARY_BODY_BYTES)
            .ok_or_else(invalid_response)?;
        let mut chunk = Vec::with_capacity(size + 1);
        if let Some(byte) = pending_byte.take() {
            chunk.push(byte);
        }
        chunk.extend_from_slice(&bytes);
        if chunk.len() % 2 != 0 {
            pending_byte = chunk.pop();
        }
        if !chunk.is_empty() {
            sink.push_generated_audio(&chunk, sample_rate_hz, 1, PcmSampleFormat::S16Le)
                .inspect_err(|error| {
                    eprintln!("VPR {provider} stage=pcm_sink failed kind={:?}", error.kind);
                })?;
        }
    }
    if total == 0 || pending_byte.is_some() {
        eprintln!("VPR {provider} stage=pcm_end failed reason=empty_or_partial");
        return Err(invalid_response());
    }
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let duration = u64::try_from(total)
        .unwrap_or(u64::MAX)
        .saturating_mul(1000)
        / (u64::from(sample_rate_hz) * 2);
    Ok(UsageEvidence {
        input_units: Some(u64::try_from(text_chars).unwrap_or(u64::MAX)),
        input_unit: Some(UsageUnit::TextCharacter),
        output_units: Some(duration),
        output_unit: Some(UsageUnit::AudioMillisecond),
        ..UsageEvidence::default()
    })
}

/// Legacy Speech models and unknown suffixes must not receive instructions.
fn supports_delivery_instructions(model: &str) -> bool {
    const FAMILY: &str = "gpt-4o-mini-tts";
    match model.strip_prefix(FAMILY) {
        Some("") => true,
        Some(rest) => rest.strip_prefix('-').is_some_and(|date| {
            date.len() == 10
                && date.bytes().enumerate().all(|(index, byte)| match index {
                    4 | 7 => byte == b'-',
                    _ => byte.is_ascii_digit(),
                })
        }),
        None => false,
    }
}

fn is_loopback_endpoint(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint).ok().is_some_and(|url| {
        url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost")
                    || host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            })
    })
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
