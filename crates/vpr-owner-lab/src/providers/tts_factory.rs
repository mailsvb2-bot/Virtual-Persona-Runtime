//! Provider-neutral compatibility gate and configured speech adapter construction.
//! A valid TTS provider is not sufficient: the selected avatar must accept private PCM.
use super::{ProviderDescriptor, descriptor, required_value};
use crate::StoredTtsCredential;
use vpr_integration::{RealtimeAvatarCapability, RealtimeAvatarPort, TtsPort};
use vpr_provider_elevenlabs_tts::{ElevenLabsTts, ElevenLabsTtsConfig};
use vpr_provider_openai_speech::{OpenAiSpeechConfig, OpenAiSpeechTts, speech_transport_error};

pub(super) fn ensure_avatar_pcm_compatible(avatar: &dyn RealtimeAvatarPort) -> Result<(), String> {
    if avatar
        .capabilities()
        .supports(RealtimeAvatarCapability::AudioPcmInput)
    {
        Ok(())
    } else {
        Err("canonical TTS requires an avatar adapter with private PCM input; choose a compatible avatar provider before starting a session".into())
    }
}

pub(super) fn build_tts(
    name: &str,
    stored: Option<&StoredTtsCredential>,
) -> Result<(Box<dyn TtsPort>, ProviderDescriptor), String> {
    let stored = stored.filter(|credential| credential.provider.eq_ignore_ascii_case(name));
    build_tts_configured(
        name,
        &required_value(
            "VPR_OWNER_LAB_TTS_ENDPOINT",
            stored.map(|item| item.endpoint.as_str()),
        )?,
        required_value(
            "VPR_OWNER_LAB_TTS_API_KEY",
            stored.map(|item| item.api_key.as_str()),
        )?,
        &required_value(
            "VPR_OWNER_LAB_TTS_MODEL",
            stored.map(|item| item.model.as_str()),
        )?,
        &required_value(
            "VPR_OWNER_LAB_TTS_VOICE",
            stored.map(|item| item.voice.as_str()),
        )?,
    )
}

/// Use a single owner's explicit validated TTS route without reading any
/// process-wide environment value or the legacy Windows credential source.
pub(super) fn build_tts_explicit(
    stored: &StoredTtsCredential,
) -> Result<(Box<dyn TtsPort>, ProviderDescriptor), String> {
    stored.validate()?;
    build_tts_configured(
        &stored.provider,
        &stored.endpoint,
        stored.api_key.clone(),
        &stored.model,
        &stored.voice,
    )
}

/// Resolve the exact prepared resource for the existing TTS constructor.
/// This is configuration binding only, never a readiness or rights grant.
pub(crate) fn bind_prepared_voice(
    owner: &str,
    stored: &StoredTtsCredential,
    status: &crate::PreparationStatus,
) -> Result<StoredTtsCredential, String> {
    let resource = status
        .resource_id
        .as_ref()
        .ok_or("prepared voice resource missing")?;
    let expected = match stored.provider.as_str() {
        "elevenlabs"
            if official_elevenlabs_speech_endpoint(&stored.endpoint)
                && status.external_voice_candidate() =>
        {
            elevenlabs_configuration(owner, stored)
        }
        "metrotrance-qwen" | "metrotrance-chatterbox" if status.local_voice_prepared() => {
            super::local_voice_preparation::scoped(owner, stored, &status.reference.sha256)?
                .configuration
        }
        _ => return Err("prepared voice provider mismatch".into()),
    };
    if status.configuration_sha256 != Some(expected) {
        return Err("prepared voice configuration changed".into());
    }
    let mut credential = stored.clone();
    credential.voice.clone_from(resource);
    credential.validate()?;
    Ok(credential)
}

pub(super) fn build_tts_fallback(
    name: &str,
) -> Result<(Box<dyn TtsPort>, ProviderDescriptor), String> {
    build_tts_configured(
        name,
        &required_value("VPR_OWNER_LAB_TTS_ALT_ENDPOINT", None)?,
        required_value("VPR_OWNER_LAB_TTS_ALT_API_KEY", None)?,
        &required_value("VPR_OWNER_LAB_TTS_ALT_MODEL", None)?,
        &required_value("VPR_OWNER_LAB_TTS_ALT_VOICE", None)?,
    )
}

fn build_tts_configured(
    name: &str,
    endpoint: &str,
    api_key: String,
    model: &str,
    voice: &str,
) -> Result<(Box<dyn TtsPort>, ProviderDescriptor), String> {
    if matches!(
        name,
        "piper"
            | "windows-sapi"
            | "metrotrance-qwen"
            | "metrotrance-qwen-preset"
            | "metrotrance-chatterbox"
    ) && !is_loopback_speech_endpoint(endpoint)
    {
        return Err("local TTS must use a loopback HTTP speech endpoint".into());
    }
    if name == "windows-sapi" && (model != "windows-sapi" || voice != "local") {
        return Err("Windows SAPI requires model=windows-sapi and voice=local".into());
    }
    if name == "piper"
        && (model != "piper"
            || (voice != "local" && !crate::voice_profile::PIPER_INTERIM_VOICES.contains(&voice)))
    {
        return Err("Piper requires model=piper and voice=local".into());
    }
    if let Some(reason) = speech_transport_error(name, endpoint, model) {
        return Err(reason.into());
    }
    let provider: Box<dyn TtsPort> = match name {
        "piper"
        | "windows-sapi"
        | "metrotrance-qwen"
        | "metrotrance-qwen-preset"
        | "metrotrance-chatterbox"
        | "openai-speech" => Box::new(
            OpenAiSpeechTts::new(
                OpenAiSpeechConfig::new(endpoint, api_key, model, voice)
                    .with_provider_name(name)
                    // Keep the existing owner-session format. Official Speech
                    // PCM is opt-in until streaming playback is accepted.
                    .with_stream_pcm(name == "piper"),
            )
            .map_err(|_| "OpenAI-compatible speech provider configuration rejected")?,
        ),
        "elevenlabs" => Box::new(
            ElevenLabsTts::new(ElevenLabsTtsConfig::new(
                endpoint.to_owned(),
                api_key,
                model.to_owned(),
                voice.to_owned(),
            ))
            .map_err(|_| "ElevenLabs speech provider configuration rejected")?,
        ),
        _ => return Err(format!("unsupported TTS provider: {name}")),
    };
    // A fresh private loopback port is transport detail, not provider identity.
    let fingerprint_endpoint = if is_loopback_speech_endpoint(endpoint) {
        "http://127.0.0.1:<private-loopback>/v1/audio/speech"
    } else {
        endpoint
    };
    Ok((
        provider,
        descriptor("tts", name, model, &[fingerprint_endpoint, model, voice]),
    ))
}

/// Fail closed: an opaque URL containing credentials, DNS aliases, fragments or
/// redirectable paths must not make a local speech engine an external egress.
pub(super) fn is_loopback_speech_endpoint(endpoint: &str) -> bool {
    let host_port_path = endpoint
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| endpoint.strip_prefix("http://localhost:"));
    let Some(host_port_path) = host_port_path else {
        return false;
    };
    let Some((port, path)) = host_port_path.split_once('/') else {
        return false;
    };
    port.parse::<u16>().is_ok_and(|port| port > 0) && path == "v1/audio/speech"
}

fn official_elevenlabs_speech_endpoint(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "https://api.elevenlabs.io/v1/text-to-speech"
            | "https://api.elevenlabs.io/v1/text-to-speech/"
    )
}

fn elevenlabs_configuration(owner: &str, credential: &crate::StoredTtsCredential) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(b"vpr-elevenlabs-preparation-v1");
    for field in [
        owner,
        credential.provider.as_str(),
        credential.endpoint.as_str(),
        credential.model.as_str(),
        credential.api_key.as_str(),
    ] {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    digest.finalize().into()
}

pub(crate) struct ScopedPreparationProvider {
    pub(crate) descriptor: vpr_integration::ProviderDescriptor,
    pub(crate) configuration: [u8; 32],
    pub(crate) port: Box<dyn vpr_integration::PreparationPort>,
}

fn scoped_voice_preparation(
    owner: &str,
    credential: &StoredTtsCredential,
    digest: &str,
) -> Result<ScopedPreparationProvider, String> {
    credential.validate()?;
    match credential.provider.as_str() {
        "elevenlabs" => {
            if !official_elevenlabs_speech_endpoint(&credential.endpoint) {
                return Err(
                    "preparation and speech must use the same official ElevenLabs API".into(),
                );
            }
            let configuration = elevenlabs_configuration(owner, credential);
            let port = vpr_provider_elevenlabs_tts::ElevenLabsPreparation::new(
                credential.api_key.clone(),
                configuration,
            )
            .map_err(|_| "preparation adapter unavailable")?;
            Ok(ScopedPreparationProvider {
                descriptor: vpr_integration::ProviderDescriptor {
                    provider: "elevenlabs".into(),
                    model: "instant-voice-cloning".into(),
                    representation: Some(digest.to_owned()),
                },
                configuration,
                port: Box::new(port),
            })
        }
        "metrotrance-qwen" | "metrotrance-chatterbox" => {
            super::local_voice_preparation::scoped(owner, credential, digest)
        }
        _ => Err("configured provider has no preparation adapter".into()),
    }
}

// Recovery-only selection. Never substitute a different configuration for a
// previously dispatched operation; retired credentials cannot admit CREATE.
pub(crate) fn recovery_preparation_provider(
    owner: &str,
    status: &crate::PreparationStatus,
) -> Result<ScopedPreparationProvider, String> {
    let expected = status
        .configuration_sha256
        .ok_or("preparation configuration missing")?;
    let digest = &status.reference.sha256;
    let kind = status.reference.kind;
    if let Ok(provider) = scoped_preparation_provider(owner, kind, digest)
        && provider.configuration == expected
    {
        return Ok(provider);
    }
    let profile = crate::rt1_owner_provider_profile::profile_for_owner(owner)?
        .ok_or("preparation recovery credentials unavailable")?;
    retired_preparation_provider(owner, kind, digest, expected, &profile.retired_preparation)
}

fn retired_preparation_provider(
    owner: &str,
    kind: crate::ReferenceKind,
    digest: &str,
    expected: [u8; 32],
    retired_profiles: &[crate::rt1_owner_provider_profile::RetiredPreparationProfile],
) -> Result<ScopedPreparationProvider, String> {
    for retired in retired_profiles {
        let candidate = match kind {
            crate::ReferenceKind::Voice => retired
                .tts
                .as_ref()
                .map(|tts| scoped_voice_preparation(owner, tts, digest)),
            crate::ReferenceKind::Appearance => retired
                .musetalk
                .as_ref()
                .map(|item| super::musetalk_preparation::scoped(owner, item, digest)),
        };
        if let Some(Ok(provider)) = candidate
            && provider.configuration == expected
        {
            return Ok(provider);
        }
    }
    Err("original preparation configuration unavailable".into())
}

pub(crate) fn scoped_preparation_provider(
    owner: &str,
    kind: crate::ReferenceKind,
    digest: &str,
) -> Result<ScopedPreparationProvider, String> {
    match kind {
        crate::ReferenceKind::Voice => {
            let profile = crate::rt1_owner_provider_profile::profile_for_owner(owner)?
                .ok_or("preparation scoped credentials unavailable")?;
            profile.profile.validate()?;

            let credential = profile
                .profile
                .tts
                .ok_or("preparation TTS credentials unavailable")?;
            scoped_voice_preparation(owner, &credential, digest)
        }
        crate::ReferenceKind::Appearance => {
            if let Some(profile) = crate::rt1_owner_provider_profile::profile_for_owner(owner)?
                && let Some(preparation) = profile.musetalk_preparation.as_ref()
            {
                return super::musetalk_preparation::scoped(owner, preparation, digest);
            }
            crate::rt1_h3::scoped(owner, digest)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_realtime_as_a_model_only_speech_migration() {
        let endpoint = "https://api.openai.com/v1/audio/speech";
        let result = super::build_tts_configured(
            "openai-speech",
            endpoint,
            "fixture".into(),
            "gpt-realtime-2.1-mini",
            "marin",
        );
        assert!(result.err().unwrap().contains("Realtime API"));
        assert!(
            super::build_tts_configured(
                "openai-speech",
                endpoint,
                "fixture".into(),
                "gpt-4o-mini-tts",
                "alloy",
            )
            .is_ok()
        );
    }

    #[test]
    fn retired_voice_recovery_requires_original_owner_and_configuration() {
        use crate::rt1_owner_provider_profile::RetiredPreparationProfile;

        let owner = "owner-a";
        let digest = "a".repeat(64);
        let credential = |key: &str| StoredTtsCredential {
            provider: "metrotrance-qwen".into(),
            endpoint: "http://127.0.0.1:8897/v1/audio/speech".into(),
            api_key: key.into(),
            model: "metrotrance-qwen".into(),
            voice: digest.clone(),
        };
        let expected = scoped_voice_preparation(owner, &credential("original-key"), &digest)
            .unwrap()
            .configuration;
        let retired = [
            RetiredPreparationProfile {
                tts: Some(credential("other-key")),
                musetalk: None,
            },
            RetiredPreparationProfile {
                tts: Some(credential("original-key")),
                musetalk: None,
            },
        ];
        let recover = |owner: &str, profiles: &[RetiredPreparationProfile]| {
            retired_preparation_provider(
                owner,
                crate::ReferenceKind::Voice,
                &digest,
                expected,
                profiles,
            )
        };
        assert_eq!(recover(owner, &retired).unwrap().configuration, expected);
        assert!(recover(owner, &retired[..1]).is_err());
        assert!(recover("owner-b", &retired).is_err());
        assert!(recover(owner, &[]).is_err());
    }

    #[test]
    fn prepared_voice_cannot_be_routed_to_an_unrelated_speech_endpoint() {
        assert!(official_elevenlabs_speech_endpoint(
            "https://api.elevenlabs.io/v1/text-to-speech"
        ));
        assert!(!official_elevenlabs_speech_endpoint(
            "https://api.elevenlabs.io.evil.example/v1/text-to-speech"
        ));
        assert!(!official_elevenlabs_speech_endpoint(
            "https://api.elevenlabs.io/v1/text-to-speech?redirect=other"
        ));
        assert!(!official_elevenlabs_speech_endpoint(
            "http://api.elevenlabs.io/v1/text-to-speech"
        ));
    }

    #[test]
    fn prepared_voice_binding_rejects_changed_provider_configuration() {
        let digest = "a".repeat(64);
        let credential = StoredTtsCredential {
            provider: "metrotrance-qwen".into(),
            endpoint: "http://127.0.0.1:8897/v1/audio/speech".into(),
            api_key: "test-local-key".into(),
            model: "metrotrance-qwen".into(),
            voice: digest.clone(),
        };
        let owner = "owner-a";
        let configuration =
            super::super::local_voice_preparation::scoped(owner, &credential, &digest)
                .unwrap()
                .configuration;
        let mut status = crate::PreparationStatus {
            job_id: "job-1".into(),
            reference: crate::ReferenceSummary {
                kind: crate::ReferenceKind::Voice,
                persona_id: "persona-1".into(),
                persona_version: 1,
                media_type: "audio/wav".into(),
                sha256: digest.clone(),
                bytes: 44,
            },
            state: "validating".into(),
            dispatch_unresolved: false,
            configuration_sha256: Some(configuration),
            external_operation_id: Some("local-voice:job-1".into()),
            resource_id: Some(digest.clone()),
        };
        assert_eq!(
            bind_prepared_voice(owner, &credential, &status)
                .unwrap()
                .voice,
            digest
        );
        assert!(bind_prepared_voice("owner-b", &credential, &status).is_err());
        status.resource_id = Some("b".repeat(64));
        assert!(bind_prepared_voice(owner, &credential, &status).is_err());
    }

    #[test]
    fn private_loopback_port_does_not_change_tts_fingerprint() {
        let build = |endpoint: &str, voice: &str| {
            build_tts_configured("metrotrance-qwen", endpoint, "token".into(), "model", voice)
                .unwrap()
                .1
                .configuration_fingerprint_sha256
        };
        let a = build("http://127.0.0.1:8897/v1/audio/speech", "local");
        let b = build("http://127.0.0.1:49152/v1/audio/speech", "local");
        let c = build("http://127.0.0.1:8897/v1/audio/speech", "other");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    use std::sync::Arc;
    use vpr_provider_did_agent_streams::{
        DidAgentStreamsAvatar, DidAgentStreamsConfig, EchoPythonBackend, EchoPythonConfig,
    };
    use vpr_provider_local_open_source::{LocalOpenSourceAvatar, LocalOpenSourceAvatarConfig};

    #[test]
    fn piper_uses_server_owned_openai_wire_without_cloning_a_provider() {
        let (tts, descriptor) = build_tts_configured(
            "piper",
            "http://127.0.0.1:8897/v1/audio/speech",
            "test-local-bearer".into(),
            "piper",
            "local",
        )
        .expect("Piper must be a first-class local TTS provider");
        assert_eq!(descriptor.provider, "piper");
        assert_eq!(tts.descriptor().provider, "piper");
    }

    #[test]
    fn local_speech_never_allows_non_loopback_or_ambiguous_endpoints() {
        for endpoint in [
            "https://example.test/v1/audio/speech",
            "http://example.test:8897/v1/audio/speech",
            "http://127.0.0.1:8897@evil.test/v1/audio/speech",
            "http://127.0.0.1:8897/v1/audio/speech?remote=1",
            "http://127.0.0.1:8897/other",
            "http://localhost:0/v1/audio/speech",
        ] {
            for provider in [
                "piper",
                "windows-sapi",
                "metrotrance-qwen",
                "metrotrance-qwen-preset",
                "metrotrance-chatterbox",
            ] {
                let result = build_tts_configured(
                    provider,
                    endpoint,
                    "private-key".into(),
                    provider,
                    "local",
                );
                assert!(result.is_err(), "unsafe {provider} endpoint: {endpoint}");
            }
        }
        assert!(is_loopback_speech_endpoint(
            "http://localhost:8897/v1/audio/speech"
        ));
    }

    #[test]
    fn qwen_preset_uses_existing_server_owned_tts_port_only() {
        let (tts, descriptor) = build_tts_configured(
            "metrotrance-qwen-preset",
            "http://127.0.0.1:8897/v1/audio/speech",
            "private-token".into(),
            "metrotrance-qwen-preset",
            "local",
        )
        .expect("preset voice must reuse existing PCM publication path");
        assert_eq!(tts.descriptor().provider, "metrotrance-qwen-preset");
        assert_eq!(descriptor.provider, "metrotrance-qwen-preset");
        assert!(
            build_tts_configured(
                "metrotrance-qwen-preset",
                "https://external.example.test/v1/audio/speech",
                "private-token".into(),
                "metrotrance-qwen-preset",
                "local",
            )
            .is_err()
        );
    }

    #[test]
    fn native_windows_voice_uses_private_tts_and_rejects_wrong_identity() {
        let (tts, descriptor) = build_tts_configured(
            "windows-sapi",
            "http://127.0.0.1:8897/v1/audio/speech",
            "private-token".into(),
            "windows-sapi",
            "local",
        )
        .unwrap();
        assert_eq!(tts.descriptor().provider, "windows-sapi");
        assert_eq!(descriptor.provider, "windows-sapi");
        assert!(
            build_tts_configured(
                "windows-sapi",
                "http://127.0.0.1:8897/v1/audio/speech",
                "private-token".into(),
                "windows-sapi",
                "speaker-custom",
            )
            .is_err()
        );
    }

    #[test]
    fn piper_mismatched_model_or_voice_fails_before_session_start() {
        assert!(
            build_tts_configured(
                "piper",
                "http://127.0.0.1:8897/v1/audio/speech",
                "private".into(),
                "metrotrance-qwen",
                "local"
            )
            .is_err()
        );
        assert!(
            build_tts_configured(
                "piper",
                "http://127.0.0.1:8897/v1/audio/speech",
                "private".into(),
                "piper",
                "speaker-clone"
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_unsupported_avatar_before_any_tts_or_session_side_effect() {
        let local = LocalOpenSourceAvatar::new(LocalOpenSourceAvatarConfig::new(
            "https://avatar.example.test",
            "token",
        ))
        .unwrap();
        assert!(ensure_avatar_pcm_compatible(&local).is_err());
    }

    #[test]
    fn accepts_only_explicit_echo_enabled_pcm_avatar() {
        let did = DidAgentStreamsAvatar::new(DidAgentStreamsConfig::new(
            "https://api.d-id.com",
            "test-key",
            "test-agent",
        ))
        .unwrap();
        assert!(ensure_avatar_pcm_compatible(&did).is_err());
        let pcm = did.with_echo_backend(Arc::new(EchoPythonBackend::new(
            EchoPythonConfig::pcm_only("python".to_owned()).unwrap(),
        )));
        assert!(ensure_avatar_pcm_compatible(&pcm).is_ok());
    }
}
