//! Owner-scoped `MuseTalk` operation transport. The canonical preparation job
//! remains the only scheduling, accounting and authorization authority.
use super::tts_factory::ScopedPreparationProvider;
use crate::rt1_owner_provider_profile::{AppearancePreparationModel, MuseTalkPreparationProfile};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use vpr_integration::{
    CancellationProbe, PreparationBinding, PreparationInput, PreparationObservation,
    PreparationOperation, PreparationPort, ProviderDescriptor, ProviderError, ProviderErrorKind,
    build_provider_http_client, read_bounded_provider_body,
};

struct Adapter {
    model: AppearancePreparationModel,
    client: reqwest::blocking::Client,
    endpoint: reqwest::Url,
    token: String,
    owner: String,
    reference: String,
    worker_configuration: String,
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

pub(crate) fn configuration(
    owner: &str,
    profile: &MuseTalkPreparationProfile,
    digest: &str,
) -> Result<[u8; 32], String> {
    profile.validate()?;
    let mut sha = Sha256::new();
    sha.update(profile.model.configuration_domain());
    for field in [
        owner,
        profile.endpoint.as_str(),
        profile.token.as_str(),
        profile.configuration_sha256.as_str(),
        digest,
    ] {
        sha.update((field.len() as u64).to_be_bytes());
        sha.update(field.as_bytes());
    }
    Ok(sha.finalize().into())
}

pub(super) fn scoped(
    owner: &str,
    profile: &MuseTalkPreparationProfile,
    digest: &str,
) -> Result<ScopedPreparationProvider, String> {
    let configuration = configuration(owner, profile, digest)?;
    Ok(ScopedPreparationProvider {
        descriptor: ProviderDescriptor {
            provider: profile.model.provider().into(),
            model: profile.model.preparation_model().into(),
            representation: Some(digest.into()),
        },
        configuration,
        port: Box::new(Adapter {
            model: profile.model,
            client: build_provider_http_client(std::time::Duration::from_secs(10))
                .map_err(|_| "MuseTalk preparation transport unavailable")?,
            endpoint: reqwest::Url::parse(&profile.endpoint)
                .map_err(|_| "invalid MuseTalk endpoint")?,
            token: profile.token.clone(),
            owner: owner.into(),
            reference: digest.into(),
            worker_configuration: profile.configuration_sha256.clone(),
            configuration,
        }),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    owner_id: String,
    persona_id: String,
    persona_version: u64,
    job_id: String,
    reference_sha256: String,
    configuration_sha256: String,
    state: String,
    avatar_sha256: Option<String>,
}

impl Adapter {
    fn operation(&self, b: &PreparationBinding) -> Result<PreparationOperation, ProviderError> {
        if b.modality != vpr_domain::Modality::Video
            || b.configuration_sha256 != self.configuration
            || self.reference.len() != 64
            || !self.reference.is_ascii()
            || !b.reference_sha256.iter().enumerate().all(|(i, byte)| {
                u8::from_str_radix(&self.reference[i * 2..i * 2 + 2], 16) == Ok(*byte)
            })
        {
            return Err(denied());
        }
        Ok(PreparationOperation {
            binding: b.clone(),
            external_id: format!("{}:{}", self.model.operation_prefix(), b.job_id.as_str()),
        })
    }

    fn request(
        &self,
        method: reqwest::Method,
        b: &PreparationBinding,
    ) -> Result<reqwest::blocking::RequestBuilder, ProviderError> {
        self.operation(b)?;
        let mut url = self.endpoint.clone();
        url.path_segments_mut()
            .map_err(|()| denied())?
            .pop_if_empty()
            .extend(["v1", "preparation", b.job_id.as_str()]);
        Ok(self
            .client
            .request(method, url)
            .bearer_auth(&self.token)
            .header("X-VPR-Owner", &self.owner)
            .header("X-VPR-Reference", &self.reference)
            .header("X-VPR-Configuration", &self.worker_configuration)
            .header("X-VPR-Persona-Version", b.persona_version.get())
            .header("X-VPR-Persona", b.persona_id.as_str().as_bytes()))
    }

    fn read(
        &self,
        response: reqwest::blocking::Response,
        b: &PreparationBinding,
    ) -> Result<PreparationObservation, ProviderError> {
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let bytes = read_bounded_provider_body(response, 8192, None)?;
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| denied())?;
        if reply.owner_id != self.owner
            || reply.persona_id != b.persona_id.as_str()
            || reply.persona_version != b.persona_version.get()
            || reply.job_id != b.job_id.as_str()
            || reply.reference_sha256 != self.reference
            || reply.configuration_sha256 != self.worker_configuration
        {
            return Err(denied());
        }
        match (reply.state.as_str(), reply.avatar_sha256) {
            ("pending", None) => Ok(PreparationObservation::Pending),
            ("cancelled", None) => Ok(PreparationObservation::Cancelled),
            ("failed", None) => Ok(PreparationObservation::Failed),
            ("created", Some(resource_id))
                if resource_id.len() == 64
                    && resource_id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
            {
                Ok(PreparationObservation::Created { resource_id })
            }
            _ => Err(denied()),
        }
    }
}

impl PreparationPort for Adapter {
    fn start(
        &self,
        input: &PreparationInput<'_>,
        cancellation: &dyn CancellationProbe,
    ) -> Result<PreparationOperation, ProviderError> {
        let operation = self.operation(input.binding)?;
        if cancellation.is_cancelled()
            || !matches!(input.media_type, "image/png" | "image/jpeg")
            || input.bytes.len() > 2 * 1024 * 1024
            || crate::rt1_reference_assets::digest(input.bytes) != self.reference
        {
            return Err(denied());
        }
        let response = self
            .request(reqwest::Method::PUT, input.binding)?
            .header("Content-Type", input.media_type)
            .body(input.bytes.to_vec())
            .send()
            .map_err(|_| unavailable())?;
        self.read(response, input.binding)?;
        Ok(operation)
    }

    fn observe(&self, op: &PreparationOperation) -> Result<PreparationObservation, ProviderError> {
        if self.operation(&op.binding)? != *op {
            return Err(denied());
        }
        let response = self
            .request(reqwest::Method::GET, &op.binding)?
            .send()
            .map_err(|_| unavailable())?;
        self.read(response, &op.binding)
    }

    fn cancel(&self, op: &PreparationOperation) -> Result<PreparationObservation, ProviderError> {
        if self.operation(&op.binding)? != *op {
            return Err(denied());
        }
        let response = self
            .request(reqwest::Method::DELETE, &op.binding)?
            .send()
            .map_err(|_| unavailable())?;
        self.read(response, &op.binding)
    }

    fn reconcile(
        &self,
        binding: &PreparationBinding,
    ) -> Result<Option<PreparationOperation>, ProviderError> {
        let op = self.operation(binding)?;
        let response = self
            .request(reqwest::Method::GET, binding)?
            .send()
            .map_err(|_| unavailable())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.read(response, binding)?;
        Ok(Some(op))
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    #[test]
    fn legacy_profile_and_flashhead_have_distinct_operation_domains() {
        let raw = serde_json::json!({
            "endpoint": "https://worker.example.test/",
            "token": "private-token",
            "configuration_sha256": "a".repeat(64)
        });
        let legacy: MuseTalkPreparationProfile = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(legacy.model, AppearancePreparationModel::MuseTalk);
        assert!(
            serde_json::to_value(&legacy)
                .unwrap()
                .get("model")
                .is_none()
        );
        let mut selected = raw;
        selected["model"] = "soulx-flashhead-lite".into();
        let flash: MuseTalkPreparationProfile = serde_json::from_value(selected).unwrap();
        let digest = "b".repeat(64);
        let old = scoped("owner", &legacy, &digest).unwrap();
        let new = scoped("owner", &flash, &digest).unwrap();
        assert_ne!(old.configuration, new.configuration);
        assert_eq!(new.descriptor.provider, "soulx-flashhead-lite");
        assert_eq!(new.descriptor.model, "flashhead-avatar-preparation");
        assert_eq!(flash.model.operation_prefix(), "flashhead");
    }
}
