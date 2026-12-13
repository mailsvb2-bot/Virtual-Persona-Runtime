//! IVC resource operations. The owner must grant biometric egress and
//! reserve funds before invoking CREATE. A created resource is not readiness.
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use vpr_integration::{
    CancellationProbe, MAX_PROVIDER_JSON_BODY_BYTES, PreparationBinding, PreparationInput,
    PreparationObservation, PreparationOperation, PreparationPort, ProviderError,
    ProviderErrorKind, build_provider_http_client, read_bounded_provider_body,
};

use super::{DEFAULT_TIMEOUT, cancelled, invalid_response, map_status};

pub struct ElevenLabsPreparation {
    client: Client,
    api_key: String,
    configuration_sha256: [u8; 32],
}

#[derive(Deserialize)]
struct CreatedVoice {
    voice_id: String,
}

#[derive(Deserialize)]
struct VoiceMetadata {
    voice_id: String,
    name: String,
    category: String,
}

#[derive(Deserialize)]
struct VoicePage {
    voices: Vec<VoiceMetadata>,
    has_more: bool,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct DeletedVoice {
    status: String,
}

fn unavailable() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::Unavailable,
        retryable: false,
    }
}

fn denied() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::PolicyDenied,
        retryable: false,
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn voice_name(binding: &PreparationBinding) -> String {
    format!("vpr-{}", binding.job_id.as_str())
}

fn decode<T: serde::de::DeserializeOwned>(
    response: Response,
    cancellation: Option<&dyn CancellationProbe>,
) -> Result<T, ProviderError> {
    if !response.status().is_success() {
        return Err(map_status(response.status().as_u16()));
    }
    let bytes = read_bounded_provider_body(response, MAX_PROVIDER_JSON_BODY_BYTES, cancellation)?;
    serde_json::from_slice(&bytes).map_err(|_| invalid_response())
}

impl ElevenLabsPreparation {
    /// Build a preparation adapter pinned to the official `ElevenLabs` API.
    ///
    /// # Errors
    /// Denies empty credentials or unavailable transport.
    pub fn new(api_key: String, configuration_sha256: [u8; 32]) -> Result<Self, ProviderError> {
        if api_key.trim().is_empty() || configuration_sha256 == [0; 32] {
            return Err(denied());
        }
        let client = build_provider_http_client(DEFAULT_TIMEOUT).map_err(|_| unavailable())?;
        Ok(Self {
            client,
            api_key,
            configuration_sha256,
        })
    }

    fn validate_binding(&self, binding: &PreparationBinding) -> Result<(), ProviderError> {
        let id = binding.job_id.as_str();
        if !binding.is_voice()
            || binding.configuration_sha256 != self.configuration_sha256
            || id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(denied());
        }
        Ok(())
    }

    fn resource_url(&self, operation: &PreparationOperation) -> Result<String, ProviderError> {
        self.validate_binding(&operation.binding)?;
        if !valid_id(&operation.external_id) {
            return Err(invalid_response());
        }
        Ok(format!(
            "https://api.elevenlabs.io/v1/voices/{}",
            operation.external_id
        ))
    }

    fn lookup(
        &self,
        operation: &PreparationOperation,
    ) -> Result<Option<VoiceMetadata>, ProviderError> {
        let response = self
            .client
            .get(self.resource_url(operation)?)
            .header("xi-api-key", &self.api_key)
            .send()
            .map_err(|_| unavailable())?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        let voice: VoiceMetadata = decode(response, None)?;
        if voice.voice_id != operation.external_id
            || voice.name != voice_name(&operation.binding)
            || voice.category != "cloned"
        {
            return Err(denied());
        }
        Ok(Some(voice))
    }
}

impl PreparationPort for ElevenLabsPreparation {
    fn start(
        &self,
        input: &PreparationInput<'_>,
        cancellation: &dyn CancellationProbe,
    ) -> Result<PreparationOperation, ProviderError> {
        self.validate_binding(input.binding)?;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if input.bytes.is_empty() || input.bytes.len() > 2 * 1024 * 1024 {
            return Err(invalid_response());
        }
        let filename = match input.media_type {
            "audio/wav" => "reference.wav",
            "audio/webm" => "reference.webm",
            _ => return Err(invalid_response()),
        };
        // Bounded multipart encoding, with a collision check against the
        // complete reference. No filesystem staging or credential in URLs.
        let boundary = format!("vpr-boundary-{}", input.binding.job_id.as_str());
        if input
            .bytes
            .windows(boundary.len())
            .any(|part| part == boundary.as_bytes())
        {
            return Err(invalid_response());
        }
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\n{}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files[]\"; filename=\"{filename}\"\r\nContent-Type: {}\r\n\r\n",
            voice_name(input.binding), input.media_type
        ).into_bytes();
        body.extend_from_slice(input.bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let response = self
            .client
            .post("https://api.elevenlabs.io/v1/voices/add")
            .header("xi-api-key", &self.api_key)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .map_err(|_| unavailable())?;
        // Retain a late CREATE receipt even after local cancellation.
        let created: CreatedVoice = decode(response, None)?;
        if !valid_id(&created.voice_id) {
            return Err(invalid_response());
        }
        // Verification-required resources remain tracked; observe never
        // promotes resource existence into a verified voice.
        Ok(PreparationOperation {
            binding: input.binding.clone(),
            external_id: created.voice_id,
        })
    }

    fn observe(
        &self,
        operation: &PreparationOperation,
    ) -> Result<PreparationObservation, ProviderError> {
        if self.lookup(operation)?.is_some() {
            Ok(PreparationObservation::Created {
                resource_id: operation.external_id.clone(),
            })
        } else {
            Ok(PreparationObservation::Unknown)
        }
    }

    fn cancel(
        &self,
        operation: &PreparationOperation,
    ) -> Result<PreparationObservation, ProviderError> {
        if self.lookup(operation)?.is_none() {
            return Ok(PreparationObservation::Unknown);
        }
        let response = self
            .client
            .delete(self.resource_url(operation)?)
            .header("xi-api-key", &self.api_key)
            .send()
            .map_err(|_| unavailable())?;
        let deleted: DeletedVoice = decode(response, None)?;
        if deleted.status == "ok" && self.lookup(operation)?.is_none() {
            Ok(PreparationObservation::Cancelled)
        } else {
            Ok(PreparationObservation::Unknown)
        }
    }

    fn reconcile(
        &self,
        binding: &PreparationBinding,
    ) -> Result<Option<PreparationOperation>, ProviderError> {
        self.validate_binding(binding)?;
        let name = voice_name(binding);
        let mut cursor: Option<String> = None;
        let mut found = None;
        for _ in 0..20 {
            let mut url = reqwest::Url::parse("https://api.elevenlabs.io/v2/voices")
                .map_err(|_| invalid_response())?;
            url.query_pairs_mut()
                .append_pair("search", &name)
                .append_pair("voice_type", "personal")
                .append_pair("category", "cloned")
                .append_pair("page_size", "100")
                .append_pair("include_total_count", "false");
            if let Some(token) = &cursor {
                url.query_pairs_mut().append_pair("next_page_token", token);
            }
            let response = self
                .client
                .get(url)
                .header("xi-api-key", &self.api_key)
                .send()
                .map_err(|_| unavailable())?;
            let page: VoicePage = decode(response, None)?;
            for voice in page.voices {
                if voice.name == name && voice.category == "cloned" {
                    if found.is_some() || !valid_id(&voice.voice_id) {
                        return Err(invalid_response());
                    }
                    found = Some(PreparationOperation {
                        binding: binding.clone(),
                        external_id: voice.voice_id,
                    });
                }
            }
            if !page.has_more {
                return Ok(found);
            }
            let next = page
                .next_page_token
                .filter(|token| !token.is_empty() && token.len() <= 1024)
                .ok_or_else(invalid_response)?;
            if cursor.as_ref() == Some(&next) {
                return Err(invalid_response());
            }
            cursor = Some(next);
        }
        Err(unavailable())
    }
}
