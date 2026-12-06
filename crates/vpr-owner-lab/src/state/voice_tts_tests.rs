use super::*;
struct TestCanonicalTts {
    stats: Arc<VoiceStats>,
    qwen: bool,
}

impl TtsPort for TestCanonicalTts {
    fn descriptor(&self) -> ProviderDescriptor {
        descriptor(if self.qwen {
            "metrotrance-qwen"
        } else {
            "metrotrance-chatterbox"
        })
    }

    fn synthesize(
        &self,
        _request: &TtsRequest,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        if self.qwen {
            self.stats.tts_qwen.fetch_add(1, Ordering::SeqCst);
        } else {
            self.stats.tts_chatterbox.fetch_add(1, Ordering::SeqCst);
        }
        sink.push_generated_audio(&[0_u8; 320], 16_000, 1, PcmSampleFormat::S16Le)?;
        Ok(UsageEvidence::default())
    }
}

#[test]
fn connection_greeting_uses_one_fresh_authorized_pcm_turn_without_browser_command() {
    let (engine, stats, _) = voice_engine(false);
    let mut engine = engine.with_named_tts(
        "piper".to_owned(),
        Box::new(TestCanonicalTts {
            stats: Arc::clone(&stats),
            qwen: true,
        }),
    );
    let greeting = engine.prepare_connection_greeting().unwrap();
    assert!(greeting.client_command.is_none());
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), 1);
    assert_eq!(stats.avatar_text.load(Ordering::SeqCst), 0);
    assert_eq!(stats.tts_qwen.load(Ordering::SeqCst), 1);
    engine.revoke_authority().unwrap();
    assert!(engine.prepare_connection_greeting().is_err());
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), 1);
}

#[test]
fn interrupted_reply_resume_uses_same_tts_pcm_owner_and_no_browser_did_speak() {
    let (engine, stats, _) = voice_engine(false);
    let mut engine = engine.with_named_tts(
        "piper".to_owned(),
        Box::new(TestCanonicalTts {
            stats: Arc::clone(&stats),
            qwen: true,
        }),
    );
    let original = engine.voice_turn(sample_pcm(), |_| {}).unwrap();
    assert!(original.client_command.is_none());
    let pcm_before = stats.avatar_pcm.load(Ordering::SeqCst);
    let tts_before = stats.tts_qwen.load(Ordering::SeqCst);
    let result = engine.prepare_resumed_speech("Продолжаю ответ.").unwrap();
    assert!(
        result.client_command.is_none(),
        "Echo never creates browser did.speak"
    );
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), pcm_before + 1);
    assert_eq!(stats.tts_qwen.load(Ordering::SeqCst), tts_before + 1);
    assert_eq!(stats.avatar_text.load(Ordering::SeqCst), 0);
    assert!(result.evidence_turn_sequence > original.evidence_turn_sequence);
    engine.revoke_authority().unwrap();
    assert!(engine.prepare_resumed_speech("После отзыва.").is_err());
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), pcm_before + 1);
}

#[test]
fn voice_tts_selection_is_frozen_during_active_avatar_session() {
    let (engine, stats, _) = voice_engine(false);
    let mut engine = engine
        .with_named_tts(
            "metrotrance-qwen".to_owned(),
            Box::new(TestCanonicalTts {
                stats: Arc::clone(&stats),
                qwen: true,
            }),
        )
        .with_tts_fallback(
            "metrotrance-chatterbox".to_owned(),
            Box::new(TestCanonicalTts {
                stats: Arc::clone(&stats),
                qwen: false,
            }),
        );
    // The fixture already owns an active avatar session; selection must be immutable.
    let first = engine.voice_turn(sample_pcm(), |_| {}).unwrap();
    engine
        .acknowledge_voice_playback(first.evidence_turn_sequence, first.evidence_output_sequence)
        .unwrap();
    // Changing provider mid-session would invalidate the frozen provider-state.
    assert!(
        engine
            .select_tts_provider("metrotrance-chatterbox")
            .is_err()
    );
    let second = engine.voice_turn(sample_pcm(), |_| {}).unwrap();
    engine
        .acknowledge_voice_playback(
            second.evidence_turn_sequence,
            second.evidence_output_sequence,
        )
        .unwrap();
    assert_eq!(stats.tts_qwen.load(Ordering::SeqCst), 2);
    assert_eq!(stats.tts_chatterbox.load(Ordering::SeqCst), 0);
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), 2);
    assert_eq!(stats.avatar_text.load(Ordering::SeqCst), 0);
    assert_eq!(stats.avatar_creates.load(Ordering::SeqCst), 1);
}

#[test]
fn tts_selection_after_closed_session_changes_only_next_session_provider() {
    let (engine, stats, _) = voice_engine(false);
    let mut engine = engine
        .with_named_tts(
            "metrotrance-qwen".to_owned(),
            Box::new(TestCanonicalTts {
                stats: Arc::clone(&stats),
                qwen: true,
            }),
        )
        .with_tts_fallback(
            "metrotrance-chatterbox".to_owned(),
            Box::new(TestCanonicalTts {
                stats: Arc::clone(&stats),
                qwen: false,
            }),
        );
    assert!(
        engine
            .select_tts_provider("metrotrance-chatterbox")
            .is_err()
    );
    engine.close().unwrap();
    assert_eq!(engine.status().session_state, "closed");
    engine
        .select_tts_provider("metrotrance-chatterbox")
        .unwrap();
    assert_eq!(engine.tts_selection()["active"], "metrotrance-chatterbox");
    assert_eq!(engine.tts_selection()["alternate"], "metrotrance-qwen");
    assert_eq!(stats.tts_qwen.load(Ordering::SeqCst), 0);
    assert_eq!(stats.tts_chatterbox.load(Ordering::SeqCst), 0);
}

struct BlockingCanonicalTts {
    started: mpsc::Sender<()>,
}

impl TtsPort for BlockingCanonicalTts {
    fn descriptor(&self) -> ProviderDescriptor {
        descriptor("blocking-canonical-tts")
    }

    fn synthesize(
        &self,
        _request: &TtsRequest,
        cancellation: &dyn CancellationProbe,
        _sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.started.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if cancellation.is_cancelled() {
                return Err(cancelled());
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(ProviderError {
            kind: ProviderErrorKind::Timeout,
            retryable: false,
        })
    }
}

#[test]
fn interrupt_during_canonical_tts_never_publishes_pcm_to_avatar() {
    let (engine, stats, _) = voice_engine(false);
    let (tts_started_tx, tts_started_rx) = mpsc::channel();
    let mut engine = engine.with_named_tts(
        "metrotrance-qwen".to_owned(),
        Box::new(BlockingCanonicalTts {
            started: tts_started_tx,
        }),
    );
    let (handle_tx, handle_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        engine.voice_turn(sample_pcm(), |handle| {
            handle_tx.send(handle).unwrap();
        })
    });
    let interrupt = handle_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    tts_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    interrupt.interrupt().unwrap();
    let result = worker.join().unwrap();
    assert_eq!(
        result,
        Err(LabError::Runtime(vpr_domain::Rt0ReasonCode::TurnCancelled))
    );
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), 0);
    assert_eq!(stats.avatar_text.load(Ordering::SeqCst), 0);
}

#[test]
fn visitor_typed_question_generates_real_server_owned_pcm_without_stt() {
    let (engine, stats) = reviewed_visitor_voice_engine();
    let mut engine = engine.with_named_tts(
        "piper".to_owned(),
        Box::new(TestCanonicalTts {
            stats: Arc::clone(&stats),
            qwen: true,
        }),
    );
    let mut segments = Vec::new();
    let answer = engine
        .text_voice_turn_streaming(
            "Ответьте на вопрос посетителя",
            |_| {},
            |segment| {
                assert!(segment.client_command.is_none());
                segments.push(segment);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(answer.reply, "Всё хорошо.");
    assert!(!segments.is_empty());
    assert_eq!(
        answer.evidence_turn_sequence,
        segments[0].evidence_turn_sequence
    );
    assert_eq!(
        answer.evidence_output_sequence,
        segments[0].evidence_output_sequence
    );
    assert_eq!(stats.stt.load(Ordering::SeqCst), 0);
    assert_eq!(stats.llm.load(Ordering::SeqCst), 1);
    assert_eq!(stats.avatar_text.load(Ordering::SeqCst), 0);
    assert!(stats.avatar_pcm.load(Ordering::SeqCst) > 0);
    assert!(stats.tts_qwen.load(Ordering::SeqCst) > 0);
}

#[test]
fn visitor_typed_question_never_generates_silent_text_only_fallback() {
    let (mut engine, stats) = reviewed_visitor_voice_engine();
    let mut sent = 0;
    let result = engine.text_voice_turn_streaming(
        "Где голос?",
        |_| {},
        |_| {
            sent += 1;
            Ok(())
        },
    );
    assert!(result.is_err(), "missing canonical TTS must fail closed");
    assert_eq!(sent, 0);
    assert_eq!(stats.llm.load(Ordering::SeqCst), 0);
    assert_eq!(stats.avatar_text.load(Ordering::SeqCst), 0);
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), 0);
}

#[test]
fn browser_audio_uses_canonical_turn_without_avatar_creation() {
    let stats = Arc::new(VoiceStats::default());
    let mut engine = OwnerLabEngine::new(
        Box::new(VoiceAvatar {
            stats: Arc::clone(&stats),
        }),
        false,
    )
    .unwrap()
    .with_owner_text_egress()
    .with_reviewed_profile(reviewed_profile())
    .unwrap()
    .with_stt(Box::new(ImmediateStt {
        stats: Arc::clone(&stats),
    }))
    .with_llm(Box::new(VoiceLlm {
        stats: Arc::clone(&stats),
        block_until_cancelled: false,
        started: None,
    }))
    .with_tts(Box::new(TestCanonicalTts {
        stats: Arc::clone(&stats),
        qwen: true,
    }));
    engine
        .start_text_only(OwnerLabStartRequest { consent: true })
        .unwrap();
    assert!(engine.begin_voice_input(|_| {}).is_err());
    engine.close().unwrap();
    engine
        .start_voice_only(OwnerLabStartRequest { consent: true })
        .unwrap();
    assert!(engine.browser_voice_session());
    let playback = engine.voice_playback_registry();
    let mut previous_turn = 0;
    for _ in 0..2 {
        let mut input = engine.begin_voice_input(|_| {}).unwrap();
        input.push_audio(&sample_pcm()).unwrap();
        let mut segments = Vec::new();
        let result = engine
            .finish_voice_input_streaming(input, |segment| {
                segments.push(segment);
                Ok(())
            })
            .unwrap();
        assert_eq!(result.transcript, "Как дела?");
        assert_eq!(result.reply, "Всё хорошо.");
        assert!(result.evidence_turn_sequence > previous_turn);
        previous_turn = result.evidence_turn_sequence;
        assert!(!segments.is_empty());
        assert!(
            playback
                .acknowledge_voice_playback_complete(
                    result.evidence_turn_sequence,
                    result.evidence_output_sequence,
                )
                .is_err(),
            "staged PCM must not count as played"
        );
        for segment in segments {
            assert!(segment.client_command.is_none());
            let audio = segment.browser_audio.unwrap();
            assert_eq!(audio.pcm.len(), 320);
            assert_eq!(audio.sample_rate_hz, 16_000);
            assert_eq!(audio.channels, 1);
            playback
                .acknowledge_voice_delivery_sent(
                    segment.evidence_turn_sequence,
                    segment.evidence_output_sequence,
                )
                .unwrap();
            playback
                .acknowledge_browser_playback(
                    segment.evidence_turn_sequence,
                    segment.evidence_output_sequence,
                )
                .unwrap();
        }
        playback
            .acknowledge_voice_playback_complete(
                result.evidence_turn_sequence,
                result.evidence_output_sequence,
            )
            .unwrap();
    }
    assert_eq!(stats.stt.load(Ordering::SeqCst), 2);
    assert_eq!(stats.llm.load(Ordering::SeqCst), 2);
    assert_eq!(stats.avatar_creates.load(Ordering::SeqCst), 0);
    assert_eq!(stats.avatar_pcm.load(Ordering::SeqCst), 0);
    assert_eq!(stats.tts_qwen.load(Ordering::SeqCst), 2);
    engine.close().unwrap();
    assert!(!engine.browser_voice_session());
    assert!(
        playback
            .acknowledge_browser_playback(previous_turn, 1)
            .is_err()
    );
}
