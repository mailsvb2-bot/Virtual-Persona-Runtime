//! Read-only preparation of the existing pinned `MetroTrance` speech resource.
//! No second voice store, model loader, or CREATE operation.
use super::tts_factory::{ScopedPreparationProvider, is_loopback_speech_endpoint};
use crate::StoredTtsCredential;
use sha2::{Digest, Sha256};
use vpr_integration::{
    CancellationProbe, PreparationBinding, PreparationInput, PreparationObservation,
    PreparationOperation, PreparationPort, ProviderDescriptor, ProviderError, ProviderErrorKind,
    build_provider_http_client, read_bounded_provider_body,
};

struct LocalVoicePreparation {
    client: reqwest::blocking::Client,
    endpoint: String,
    token: String,
    provider: String,
    digest: String,
    configuration: [u8; 32],
}

fn denied() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::PolicyDenied,
        retryable: false,
    }
}

fn unavailable() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::Unavailable,
        retryable: true,
    }
}

fn configuration(owner: &str, credential: &StoredTtsCredential) -> [u8; 32] {
    let mut sha = Sha256::new();
    sha.update(b"vpr-local-voice-preparation-v1");
    for field in [
        owner,
        &credential.provider,
        &credential.endpoint,
        &credential.model,
        &credential.voice,
        &credential.api_key,
    ] {
        sha.update((field.len() as u64).to_be_bytes());
        sha.update(field.as_bytes());
    }
    sha.finalize().into()
}

pub(super) fn scoped(
    owner: &str,
    credential: &StoredTtsCredential,
    digest: &str,
) -> Result<ScopedPreparationProvider, String> {
    if !matches!(
        credential.provider.as_str(),
        "metrotrance-qwen" | "metrotrance-chatterbox"
    ) || !is_loopback_speech_endpoint(&credential.endpoint)
        || credential.model != credential.provider
        || credential.voice != digest
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("local voice must use the exact pinned reference and model".into());
    }
    let endpoint = credential
        .endpoint
        .strip_suffix("/speech")
        .ok_or("local speech endpoint invalid")?;
    let configuration = configuration(owner, credential);
    let port = LocalVoicePreparation {
        client: build_provider_http_client(std::time::Duration::from_secs(5))
            .map_err(|_| "local preparation transport unavailable")?,
        endpoint: format!("{endpoint}/reference"),
        token: credential.api_key.clone(),
        provider: credential.provider.clone(),
        digest: digest.to_owned(),
        configuration,
    };
    Ok(ScopedPreparationProvider {
        descriptor: ProviderDescriptor {
            provider: credential.provider.clone(),
            model: credential.model.clone(),
            representation: Some(digest.to_owned()),
        },
        configuration,
        port: Box::new(port),
    })
}

impl LocalVoicePreparation {
    fn operation(
        &self,
        binding: &PreparationBinding,
    ) -> Result<PreparationOperation, ProviderError> {
        if !binding.is_voice()
            || binding.configuration_sha256 != self.configuration
            || !binding
                .reference_sha256
                .iter()
                .enumerate()
                .all(|(i, b)| u8::from_str_radix(&self.digest[i * 2..i * 2 + 2], 16) == Ok(*b))
        {
            return Err(denied());
        }
        Ok(PreparationOperation {
            binding: binding.clone(),
            external_id: format!("local-voice:{}", binding.job_id.as_str()),
        })
    }

    fn verify_route(&self) -> Result<(), ProviderError> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Proof {
            provider: String,
            reference_sha256: String,
        }
        let response = self
            .client
            .get(&self.endpoint)
            .bearer_auth(&self.token)
            .send()
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let body = read_bounded_provider_body(response, 4096, None)?;
        let proof: Proof = serde_json::from_slice(&body).map_err(|_| denied())?;
        if proof.provider != self.provider || proof.reference_sha256 != self.digest {
            return Err(denied());
        }
        Ok(())
    }
}

impl PreparationPort for LocalVoicePreparation {
    fn start(
        &self,
        input: &PreparationInput<'_>,
        cancellation: &dyn CancellationProbe,
    ) -> Result<PreparationOperation, ProviderError> {
        let operation = self.operation(input.binding)?;
        if cancellation.is_cancelled()
            || input.media_type != "audio/wav"
            || crate::rt1_reference_assets::digest(input.bytes) != self.digest
        {
            return Err(denied());
        }
        self.verify_route()?;
        Ok(operation)
    }

    fn observe(
        &self,
        operation: &PreparationOperation,
    ) -> Result<PreparationObservation, ProviderError> {
        if self.operation(&operation.binding)? != *operation {
            return Err(denied());
        }
        self.verify_route()?;
        // Route existence is not speaker quality, consent or public readiness.
        Ok(PreparationObservation::Created {
            resource_id: self.digest.clone(),
        })
    }

    fn cancel(
        &self,
        operation: &PreparationOperation,
    ) -> Result<PreparationObservation, ProviderError> {
        if self.operation(&operation.binding)? != *operation {
            return Err(denied());
        }
        // This read-only adapter never creates a provider-owned resource.
        Ok(PreparationObservation::Cancelled)
    }

    fn reconcile(
        &self,
        binding: &PreparationBinding,
    ) -> Result<Option<PreparationOperation>, ProviderError> {
        self.operation(binding).map(Some)
    }
}
