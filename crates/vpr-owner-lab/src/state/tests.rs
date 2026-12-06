use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use vpr_domain::{
    ConstitutionBoundary, DerivationKind, OwnerClaim, OwnerClaimRecord, SourceKind,
    VerificationState,
};
use vpr_integration::{
    CancellationProbe, ProviderDescriptor, ProviderError, ProviderErrorKind,
    RealtimeAvatarCapabilities, RealtimeAvatarClientControl, RealtimeAvatarSession,
    RealtimeAvatarTransport, WebRtcIceCandidate, WebRtcIceServer, WebRtcSessionDescription,
};

use super::readiness::LabModalityState;
use super::*;

#[derive(Default)]
struct Stats {
    create: AtomicUsize,
    answer: AtomicUsize,
    ice: AtomicUsize,
    text: AtomicUsize,
    close: AtomicUsize,
    stop: AtomicUsize,
    fail_create: AtomicUsize,
    fail_close: AtomicUsize,
    hold_create: AtomicBool,
    create_entered: AtomicBool,
    release_create: AtomicBool,
}

struct FakeAvatar {
    stats: Arc<Stats>,
    server_echo: bool,
}

impl RealtimeAvatarPort for FakeAvatar {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider: "fake-avatar".into(),
            model: "fake-realtime".into(),
            representation: Some("owner".into()),
        }
    }

    fn capabilities(&self) -> RealtimeAvatarCapabilities {
        RealtimeAvatarCapabilities::new([RealtimeAvatarCapability::TextInput])
    }

    fn create_session(
        &self,
        cancellation: &dyn CancellationProbe,
    ) -> Result<RealtimeAvatarSession, ProviderError> {
        assert!(!cancellation.is_cancelled());
        self.stats.create.fetch_add(1, Ordering::SeqCst);
        self.stats.create_entered.store(true, Ordering::Release);
        if self.stats.hold_create.load(Ordering::Acquire) {
            // Reproduce an uncooperative provider that finishes CREATE after STOP.
            while !self.stats.release_create.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        if self.stats.fail_create.load(Ordering::SeqCst) > 0 {
            self.stats.fail_create.fetch_sub(1, Ordering::SeqCst);
            return Err(ProviderError {
                kind: ProviderErrorKind::Unavailable,
                retryable: true,
            });
        }
        if self.server_echo {
            return Ok(RealtimeAvatarSession {
                provider_resource_id: "echo-resource".into(),
                provider_session_id: "echo-session".into(),
                transport: RealtimeAvatarTransport::LiveKit {
                    server_url: "wss://livekit.example.test".into(),
                    token: "viewer-test-token".into(),
                },
            });
        }
        Ok(RealtimeAvatarSession {
            provider_resource_id: "stream-secret".into(),
            provider_session_id: "session-secret".into(),
            transport: RealtimeAvatarTransport::WebRtc {
                offer: WebRtcSessionDescription {
                    kind: "offer".into(),
                    sdp: "v=0\r\n".into(),
                },
                ice_servers: vec![WebRtcIceServer {
                    urls: vec!["stun:example.test".into()],
                    username: None,
                    credential: None,
                }],
            },
        })
    }

    fn submit_answer(
        &self,
        _session: &RealtimeAvatarSession,
        _answer: &WebRtcSessionDescription,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        assert!(!cancellation.is_cancelled());
        self.stats.answer.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn submit_ice_candidate(
        &self,
        _session: &RealtimeAvatarSession,
        _candidate: &WebRtcIceCandidate,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        assert!(!cancellation.is_cancelled());
        self.stats.ice.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn speak_text(
        &self,
        _session: &RealtimeAvatarSession,
        _text: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        assert!(!cancellation.is_cancelled());
        self.stats.text.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn speak_audio_url(
        &self,
        _session: &RealtimeAvatarSession,
        _audio_url: &str,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    fn client_control(
        &self,
        _session: &RealtimeAvatarSession,
    ) -> Option<RealtimeAvatarClientControl> {
        self.server_echo.then_some(RealtimeAvatarClientControl {
            event_route: None,
            interrupt: false,
            interrupt_requires_playback_id: false,
            text_input: false,
        })
    }

    fn interrupt(
        &self,
        _session: &RealtimeAvatarSession,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        assert!(!cancellation.is_cancelled());
        if !self.server_echo {
            return Err(ProviderError {
                kind: ProviderErrorKind::Unavailable,
                retryable: false,
            });
        }
        self.stats.stop.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn close_session(&self, _session: &RealtimeAvatarSession) -> Result<(), ProviderError> {
        self.stats.close.fetch_add(1, Ordering::SeqCst);
        if self.stats.fail_close.load(Ordering::SeqCst) > 0 {
            self.stats.fail_close.fetch_sub(1, Ordering::SeqCst);
            return Err(ProviderError {
                kind: ProviderErrorKind::Unavailable,
                retryable: true,
            });
        }
        Ok(())
    }
}

fn engine_with_failures(
    egress_enabled: bool,
    create_failures: usize,
    close_failures: usize,
) -> (OwnerLabEngine, Arc<Stats>) {
    let stats = Arc::new(Stats::default());
    stats.fail_create.store(create_failures, Ordering::SeqCst);
    stats.fail_close.store(close_failures, Ordering::SeqCst);
    let provider = FakeAvatar {
        stats: Arc::clone(&stats),
        server_echo: false,
    };
    (
        OwnerLabEngine::new(Box::new(provider), egress_enabled).unwrap(),
        stats,
    )
}

fn engine(egress_enabled: bool) -> (OwnerLabEngine, Arc<Stats>) {
    engine_with_failures(egress_enabled, 0, 0)
}

fn reviewed_profile() -> PersonaProfile {
    let mut profile = PersonaProfile::new(
        PersonaIdentity::new(
            PersonaId::new("owner-readiness").unwrap(),
            PersonaVersion::new(1).unwrap(),
            PersonaMode::DigitalTwin,
        ),
        ConstitutionBoundary::strict_digital_twin(),
    );
    let id = ClaimId::new("owner-fact").unwrap();
    profile
        .add_captured_claim(
            OwnerClaimRecord::capture(
                id.clone(),
                OwnerClaim {
                    statement: "Факт владельца".into(),
                    kind: ClaimKind::Factual,
                    source: SourceKind::Owner,
                    verification: VerificationState::Unverified,
                    derivation: DerivationKind::Direct,
                },
            )
            .unwrap(),
        )
        .unwrap();
    profile.mark_capture_complete().unwrap();
    profile.approve_claim(&id).unwrap();
    profile.approve_initial_review().unwrap();
    profile
}

#[test]
fn start_requires_process_egress_gate_and_explicit_consent() {
    let (mut disabled, disabled_stats) = engine(false);
    assert_eq!(
        disabled.start(OwnerLabStartRequest { consent: true }),
        Err(LabError::EgressDisabled)
    );
    assert_eq!(disabled_stats.create.load(Ordering::SeqCst), 0);

    let (mut no_consent, consent_stats) = engine(true);
    assert_eq!(
        no_consent.start(OwnerLabStartRequest { consent: false }),
        Err(LabError::ConsentRequired)
    );
    assert_eq!(consent_stats.create.load(Ordering::SeqCst), 0);
}

#[test]
fn visitor_session_requires_a_reviewed_persona() {
    let (mut engine, _) = engine(true);
    assert_eq!(
        engine.start_visitor(OwnerLabStartRequest { consent: true }),
        Err(LabError::InvalidState)
    );
    assert_eq!(engine.status().session_audience, None);
}

#[test]
fn browser_signaling_and_text_each_use_fresh_authorized_turns() {
    let (mut engine, stats) = engine(true);
    let bundle = engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    let LabRealtimeTransport::WebRtc { offer, .. } = bundle.transport else {
        panic!("expected WebRTC transport");
    };
    assert_eq!(offer.kind, "offer");
    assert_eq!(bundle.capabilities, vec!["text"]);

    engine
        .apply(OwnerLabTurnInput::Answer(WebRtcSessionDescription {
            kind: "answer".into(),
            sdp: "v=0 answer".into(),
        }))
        .unwrap();
    engine
        .apply(OwnerLabTurnInput::Ice(WebRtcIceCandidate {
            candidate: Some("candidate:1".into()),
            sdp_mid: Some("0".into()),
            sdp_mline_index: Some(0),
        }))
        .unwrap();
    engine
        .apply(OwnerLabTurnInput::Text("Привет".into()))
        .unwrap();

    assert_eq!(stats.create.load(Ordering::SeqCst), 1);
    assert_eq!(stats.answer.load(Ordering::SeqCst), 1);
    assert_eq!(stats.ice.load(Ordering::SeqCst), 1);
    assert_eq!(stats.text.load(Ordering::SeqCst), 1);
}

#[test]
fn server_owned_resume_uses_a_fresh_authorized_turn_and_never_returns_browser_speech() {
    let (mut engine, stats) = engine(true);
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();

    // This provider has no browser text publisher. Resume must therefore use
    // the existing canonical server-side delivery path, not be forbidden or
    // manufacture a did.speak payload.
    let resumed = engine.prepare_resumed_speech("Продолжаю ответ.").unwrap();
    assert!(resumed.client_command.is_none());
    assert!(resumed.evidence_turn_sequence > 0);
    assert!(resumed.evidence_output_sequence > 0);
    assert_eq!(stats.text.load(Ordering::SeqCst), 1);

    // The server has accepted delivery, not a browser playback receipt.
    // Do not fabricate an acknowledge_voice_playback_complete call here.

    engine.revoke_authority().unwrap();
    assert!(engine.prepare_resumed_speech("Поздний ответ.").is_err());
    assert_eq!(stats.text.load(Ordering::SeqCst), 1);
}

#[test]
fn echo_server_stop_works_while_engine_is_locked_and_after_authority_revoke() {
    let stats = Arc::new(Stats::default());
    let mut engine = OwnerLabEngine::new(
        Box::new(FakeAvatar {
            stats: Arc::clone(&stats),
            server_echo: true,
        }),
        true,
    )
    .unwrap();
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    let stop_only = engine.backend_stop_handle().expect("server Echo STOP");
    // The real HTTP voice worker holds this mutex during STT/LLM.
    // The stop-only controller has no dependency on that lock.
    let locked_engine = std::sync::Mutex::new(engine);
    let mut busy = locked_engine.lock().unwrap();
    busy.revoke_authority().unwrap();
    std::thread::spawn(move || stop_only.stop().unwrap())
        .join()
        .unwrap();
    assert_eq!(stats.stop.load(Ordering::SeqCst), 1);
    assert!(busy.apply(OwnerLabTurnInput::Text("stale".into())).is_err());
    assert_eq!(stats.text.load(Ordering::SeqCst), 0);
    busy.revoke().unwrap();
    assert_eq!(stats.close.load(Ordering::SeqCst), 1);
}

#[test]
fn revocation_handle_fences_egress_while_engine_mutex_is_held_and_is_session_scoped() {
    let (mut lab, stats) = engine(true);
    lab.start(OwnerLabStartRequest { consent: true }).unwrap();
    let revoked_session = lab.session_revocation_handle().unwrap();
    let engine_mutex = std::sync::Mutex::new(lab);
    // Simulate a long-running voice provider holding the engine mutex. The
    // independent canonical revocation must not need to acquire that mutex.
    let mut worker = engine_mutex.lock().unwrap();
    revoked_session.revoke_authority().unwrap();
    assert!(
        worker
            .apply(OwnerLabTurnInput::Text("denied".into()))
            .is_err()
    );
    assert_eq!(stats.text.load(Ordering::SeqCst), 0);
    worker.revoke().unwrap();
    worker.close().unwrap();
    worker
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    // A stale revoke-only handle cannot revoke the new session's authority.
    revoked_session.revoke_authority().unwrap();
    worker
        .apply(OwnerLabTurnInput::Text("fresh".into()))
        .unwrap();
    assert_eq!(stats.text.load(Ordering::SeqCst), 1);
}

#[test]
fn revoke_blocks_new_content_but_still_cleans_remote_avatar() {
    let (mut engine, stats) = engine(true);
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    engine.revoke().unwrap();

    assert_eq!(engine.status().session_state, "revoked");
    assert!(!engine.status().avatar_open);
    assert_eq!(stats.close.load(Ordering::SeqCst), 1);
    assert!(
        engine
            .apply(OwnerLabTurnInput::Text("late".into()))
            .is_err()
    );
    assert_eq!(stats.text.load(Ordering::SeqCst), 0);

    engine.close().unwrap();
    assert_eq!(engine.status().session_state, "closed");
}
#[test]
fn failed_provider_create_does_not_publish_a_poisoned_session() {
    let (mut engine, stats) = engine_with_failures(true, 1, 0);
    let first = engine.start(OwnerLabStartRequest { consent: true });
    assert!(matches!(
        first,
        Err(LabError::Provider(Rt0ReasonCode::ProviderUnavailable))
    ));
    assert_eq!(engine.status().session_state, "none");
    assert!(!engine.status().avatar_open);

    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    assert_eq!(engine.status().session_state, "active");
    assert!(engine.status().avatar_open);
    assert_eq!(stats.create.load(Ordering::SeqCst), 2);
}

#[test]
fn early_authority_revoke_fences_new_turns_before_provider_cleanup() {
    let (mut engine, stats) = engine_with_failures(true, 0, 1);
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();

    // No remote I/O is allowed to delay this authority transition.
    engine.revoke_authority().unwrap();
    engine.revoke_authority().unwrap();
    assert_eq!(engine.status().session_state, "revoked");
    assert!(engine.status().avatar_open);
    assert_eq!(stats.close.load(Ordering::SeqCst), 0);
    assert!(
        engine
            .apply(OwnerLabTurnInput::Text("late".into()))
            .is_err()
    );
    assert_eq!(stats.text.load(Ordering::SeqCst), 0);

    // Even a failed cleanup can never bring the authority back.
    assert!(matches!(
        engine.revoke(),
        Err(LabError::Provider(Rt0ReasonCode::ProviderUnavailable))
    ));
    assert_eq!(engine.status().session_state, "revoked");
    assert_eq!(stats.close.load(Ordering::SeqCst), 1);
    engine.revoke().unwrap();
    assert!(!engine.status().avatar_open);
    assert_eq!(stats.close.load(Ordering::SeqCst), 2);
}

#[test]
fn failed_close_revokes_authority_and_retains_remote_cleanup_for_retry() {
    let (mut engine, stats) = engine_with_failures(true, 0, 1);
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    assert!(matches!(
        engine.close(),
        Err(LabError::Provider(Rt0ReasonCode::ProviderUnavailable))
    ));
    assert_eq!(engine.status().session_state, "revoked");
    assert!(engine.status().avatar_open);
    assert!(
        engine
            .apply(OwnerLabTurnInput::Text("late".into()))
            .is_err()
    );
    assert_eq!(stats.text.load(Ordering::SeqCst), 0);
    engine.close().unwrap();
    assert_eq!(engine.status().session_state, "closed");
    assert!(!engine.status().avatar_open);
    assert_eq!(stats.close.load(Ordering::SeqCst), 2);
}

#[test]
fn repeated_revoke_retries_failed_remote_cleanup_without_reauthorizing() {
    let (mut engine, stats) = engine_with_failures(true, 0, 1);
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();

    assert!(matches!(
        engine.revoke(),
        Err(LabError::Provider(Rt0ReasonCode::ProviderUnavailable))
    ));
    assert_eq!(engine.status().session_state, "revoked");
    assert!(engine.status().avatar_open);
    assert_eq!(stats.close.load(Ordering::SeqCst), 1);

    engine.revoke().unwrap();
    assert_eq!(engine.status().session_state, "revoked");
    assert!(!engine.status().avatar_open);
    assert_eq!(stats.close.load(Ordering::SeqCst), 2);
}

#[test]
fn reviewed_persona_readiness_tracks_media_and_resets_after_correction() {
    let (mut engine, _) = engine(true);
    engine.bind_reviewed_profile(reviewed_profile()).unwrap();

    let initial = engine.status().modality_readiness;
    assert_eq!(initial.text, LabModalityState::Ready);
    assert_eq!(initial.voice, LabModalityState::NotReady);
    assert_eq!(initial.video, LabModalityState::NotReady);

    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    let preparing = engine.status().modality_readiness;
    assert_eq!(preparing.voice, LabModalityState::Preparing);
    assert_eq!(preparing.video, LabModalityState::Preparing);

    engine.mark_video_ready_from_media().unwrap();
    assert_eq!(
        engine.status().modality_readiness.video,
        LabModalityState::Ready
    );
    assert_eq!(
        engine.status().modality_readiness.voice,
        LabModalityState::Preparing
    );
    engine.mark_voice_ready_from_media().unwrap();
    assert_eq!(
        engine.status().modality_readiness.voice,
        LabModalityState::Ready
    );

    engine.close().unwrap();
    let claim = ClaimId::new("owner-fact").unwrap();
    engine
        .correct_owner_claim_with_persistence(
            &claim,
            "Исправленный факт",
            ClaimKind::Factual,
            |_| Ok(()),
        )
        .unwrap();
    let corrected = engine.status().modality_readiness;
    assert_eq!(corrected.text, LabModalityState::Ready);
    assert_eq!(corrected.voice, LabModalityState::NotReady);
    assert_eq!(corrected.video, LabModalityState::NotReady);
    assert_eq!(engine.status().persona_version, 3);
}

#[test]
fn failed_reviewed_persona_persistence_rolls_back_full_context_and_readiness() {
    let (mut engine, _) = engine(true);
    engine.bind_reviewed_profile(reviewed_profile()).unwrap();
    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    engine.mark_video_ready_from_media().unwrap();
    engine.mark_voice_ready_from_media().unwrap();

    let claim = ClaimId::new("owner-fact").unwrap();
    let before_snapshot = engine.reviewed_owner_context_snapshot().unwrap();
    let before_readiness = engine.status().modality_readiness;
    let before_history = engine
        .reviewed_owner_context
        .as_ref()
        .unwrap()
        .profile()
        .claim(&claim)
        .unwrap()
        .previous_revisions()
        .to_vec();

    assert_eq!(
        engine.correct_owner_claim_with_persistence(
            &claim,
            "Не должен сохраниться",
            ClaimKind::Factual,
            |_| Err("simulated durable-store failure".into()),
        ),
        Err(LabError::PersistenceFailed)
    );

    assert_eq!(
        engine.reviewed_owner_context_snapshot().unwrap(),
        before_snapshot
    );
    assert_eq!(engine.status().modality_readiness, before_readiness);
    assert_eq!(
        engine
            .reviewed_owner_context
            .as_ref()
            .unwrap()
            .profile()
            .claim(&claim)
            .unwrap()
            .previous_revisions(),
        before_history.as_slice()
    );
}

#[test]
fn successful_reviewed_persona_persistence_commits_exact_new_snapshot() {
    let (mut engine, _) = engine(true);
    engine.bind_reviewed_profile(reviewed_profile()).unwrap();
    let claim = ClaimId::new("owner-fact").unwrap();
    let mut persisted = None;

    engine
        .correct_owner_claim_with_persistence(
            &claim,
            "Зафиксированный новый факт",
            ClaimKind::Factual,
            |snapshot| {
                persisted = Some(snapshot.clone());
                Ok(())
            },
        )
        .unwrap();

    assert_eq!(
        persisted,
        Some(
            engine
                .reviewed_owner_context
                .as_ref()
                .unwrap()
                .durable_snapshot()
        )
    );
    assert_eq!(engine.status().persona_version, 3);
}

#[test]
fn provider_create_failure_marks_only_media_preparation_failed_and_allows_retry() {
    let (mut engine, _) = engine_with_failures(true, 1, 0);
    engine.bind_reviewed_profile(reviewed_profile()).unwrap();

    assert!(matches!(
        engine.start(OwnerLabStartRequest { consent: true }),
        Err(LabError::Provider(Rt0ReasonCode::ProviderUnavailable))
    ));
    let failed = engine.status().modality_readiness;
    assert_eq!(failed.text, LabModalityState::Ready);
    assert_eq!(failed.voice, LabModalityState::Failed);
    assert_eq!(failed.video, LabModalityState::Failed);

    engine
        .start(OwnerLabStartRequest { consent: true })
        .unwrap();
    let retry = engine.status().modality_readiness;
    assert_eq!(retry.voice, LabModalityState::Preparing);
    assert_eq!(retry.video, LabModalityState::Preparing);
}

struct SelectionOnlyTts;

impl vpr_integration::TtsPort for SelectionOnlyTts {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor {
            provider: "selection-only".to_owned(),
            model: "test".to_owned(),
            representation: None,
        }
    }

    fn synthesize(
        &self,
        _request: &vpr_integration::TtsRequest,
        _cancellation: &dyn CancellationProbe,
        _sink: &mut dyn vpr_integration::GeneratedAudioSink,
    ) -> Result<vpr_integration::UsageEvidence, ProviderError> {
        panic!("selection must not execute TTS or leak old queued audio");
    }
}

#[test]
fn prepared_tts_providers_switch_both_directions_without_restarting_avatar() {
    let (engine, stats) = engine(true);
    let mut engine = engine
        .with_named_tts("metrotrance-qwen".to_owned(), Box::new(SelectionOnlyTts))
        .with_tts_fallback(
            "metrotrance-chatterbox".to_owned(),
            Box::new(SelectionOnlyTts),
        );
    assert_eq!(engine.tts_selection()["active"], "metrotrance-qwen");
    engine
        .select_tts_provider("metrotrance-chatterbox")
        .unwrap();
    assert_eq!(engine.tts_selection()["active"], "metrotrance-chatterbox");
    engine.select_tts_provider("metrotrance-qwen").unwrap();
    assert_eq!(engine.tts_selection()["active"], "metrotrance-qwen");
    assert!(matches!(
        engine.select_tts_provider("did"),
        Err(LabError::InvalidInput)
    ));
    assert_eq!(stats.create.load(Ordering::SeqCst), 0);
}

#[test]
fn visitor_startup_interrupt_is_registered_before_remote_create() {
    let (mut engine, stats) = engine(true);
    engine.bind_reviewed_profile(reviewed_profile()).unwrap();
    let mut registered = false;
    let result =
        engine.start_visitor_with_interrupt(OwnerLabStartRequest { consent: true }, |handle| {
            registered = true;
            handle.interrupt().unwrap();
        });
    assert!(registered, "canonical startup turn must be interruptible");
    assert!(result.is_err());
    assert_eq!(
        stats.create.load(Ordering::SeqCst),
        0,
        "a revoked turn must not dispatch provider CREATE"
    );
}

#[test]
fn late_provider_create_is_compensated_after_startup_interrupt() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let (mut engine, stats) = engine(true);
    engine.bind_reviewed_profile(reviewed_profile()).unwrap();
    stats.hold_create.store(true, Ordering::Release);
    let (handle_tx, handle_rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        engine.start_visitor_with_interrupt(OwnerLabStartRequest { consent: true }, |handle| {
            handle_tx.send(handle).unwrap();
        })
    });
    let handle = handle_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let started = Instant::now();
    while !stats.create_entered.load(Ordering::Acquire)
        && started.elapsed() < Duration::from_secs(2)
    {
        std::thread::yield_now();
    }
    let provider_started = stats.create_entered.load(Ordering::Acquire);
    let interrupted = handle.interrupt();
    stats.release_create.store(true, Ordering::Release);
    let result = worker.join().unwrap();
    assert!(
        provider_started,
        "the test must reach an in-flight provider CREATE"
    );
    assert!(interrupted.is_ok());
    assert!(
        result.is_err(),
        "late provider success must not reopen visitor"
    );
    assert_eq!(
        stats.close.load(Ordering::SeqCst),
        1,
        "late provider session must receive compensating CLOSE"
    );
}

#[test]
fn visitor_private_echo_stop_capability_is_scoped_and_survives_revocation() {
    let stats = Arc::new(Stats::default());
    let mut visitor = OwnerLabEngine::new(
        Box::new(FakeAvatar {
            stats: Arc::clone(&stats),
            server_echo: true,
        }),
        true,
    )
    .unwrap();
    visitor.bind_reviewed_profile(reviewed_profile()).unwrap();
    visitor
        .start_visitor(OwnerLabStartRequest { consent: true })
        .unwrap();
    let stop = visitor
        .visitor_avatar_stop_handle()
        .expect("private Echo visitor must have a stop-only capability");
    visitor.revoke_authority().unwrap();
    stop.stop().unwrap();
    assert_eq!(stats.stop.load(Ordering::SeqCst), 1);
    assert!(
        visitor
            .apply(OwnerLabTurnInput::Text("stale".into()))
            .is_err()
    );
    visitor.stop_visitor_provider_confirmed().unwrap();
    assert_eq!(stats.close.load(Ordering::SeqCst), 1);

    let (mut webrtc, _) = engine(true);
    webrtc.bind_reviewed_profile(reviewed_profile()).unwrap();
    webrtc
        .start_visitor(OwnerLabStartRequest { consent: true })
        .unwrap();
    assert!(webrtc.visitor_avatar_stop_handle().is_none());
    webrtc.stop_visitor_provider_confirmed().unwrap();
}

#[test]
fn text_only_start_requires_reviewed_context_and_llm_without_avatar_create() {
    let (mut lab, stats) = engine(true);
    lab.bind_reviewed_profile(reviewed_profile()).unwrap();
    assert_eq!(
        lab.start_text_only(OwnerLabStartRequest { consent: true }),
        Err(LabError::InvalidState)
    );
    assert_eq!(stats.create.load(Ordering::SeqCst), 0);
}
