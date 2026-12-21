use super::*;

#[test]
fn refuses_realtime_as_a_model_only_speech_migration() {
    let endpoint = "https://api.openai.com/v1/audio/speech";
    for address in [endpoint, "https://API.OPENAI.COM:443/v1/audio/speech"] {
        let result = super::build_tts_configured(
            "openai-speech",
            address,
            "fixture".into(),
            "gpt-realtime-2.1-mini",
            "marin",
        );
        assert!(result.err().unwrap().contains("Realtime API"));
    }
    let wrong = super::build_tts_configured(
        "openai-speech",
        "https://api.openai.com/v1/realtime",
        "fixture".into(),
        "gpt-4o-mini-tts",
        "alloy",
    );
    assert!(
        wrong
            .err()
            .unwrap()
            .contains("requires https://api.openai.com/v1/audio/speech")
    );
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
    let configuration = super::super::local_voice_preparation::scoped(owner, &credential, &digest)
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
            let result =
                build_tts_configured(provider, endpoint, "private-key".into(), provider, "local");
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
