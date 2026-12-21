const APP: &str = include_str!("../ui/src/app.ts");

#[test]
fn strict_rt0_recovers_from_missing_provider_playback_done_without_promoting_evidence() {
    for marker in [
        "UNCONFIRMED_PLAYBACK_SILENCE_RECOVERY_MILLIS = 3_000",
        "voice.responseComplete",
        "voice.audioStarted",
        "!voice.providerPlaybackDone",
        "!voice.interrupted",
        "voice.playbackSilenceStartedAt !== null",
        "voice.playbackRecoveryTriggered = true",
        "\"playback_recovery_triggered\"",
        "interruptAvatar(false)",
        "postMediaEvidence(\"browser_audio_tail_observed\"",
    ] {
        assert!(
            APP.contains(marker),
            "RT0 missing-playback recovery contract is missing marker: {marker}"
        );
    }

    let recovery = APP
        .find("voice.playbackRecoveryTriggered = true")
        .expect("recovery trigger must exist");
    let recovery_tail = &APP[recovery..];
    let interrupt = recovery_tail
        .find("interruptAvatar(false)")
        .expect("recovery must fail closed through provider interrupt");
    let next_completion_post = recovery_tail.find("\"playback_completed\"");

    assert!(
        next_completion_post.is_none() || interrupt < next_completion_post.unwrap(),
        "recovery must not synthesize playback_completed before the fail-closed interrupt"
    );
}

#[test]
fn provider_playback_done_remains_the_only_success_path_for_completion_evidence() {
    assert!(
        APP.contains("normalized?.kind === \"playback_done\""),
        "provider completion event handler must remain present"
    );
    assert!(
        APP.contains("\"provider_data_received\""),
        "LiveKit data receipt must be observable without storing provider payloads"
    );
    assert!(
        APP.contains("\"provider_event_ignored\""),
        "ignored provider packets must be distinguishable from a missing data path"
    );
    assert!(
        APP.contains("\"provider_event_parse_failed\""),
        "rejected provider packets must be distinguishable from ignored packets"
    );
    assert!(
        APP.contains("\"provider_playback_done_received\""),
        "normalized provider completion must be separately observable"
    );
    assert!(
        APP.contains("voice.providerPlaybackDone = true"),
        "provider completion must set the canonical provider acknowledgement"
    );
    assert!(
        APP.contains("ensurePlaybackCompletionEvidence(voice)"),
        "provider acknowledgement must remain the playback-completion evidence path"
    );
}

#[test]
fn strict_rt0_av_sync_never_promotes_html_media_clock_fallback() {
    for marker in [
        "if (rt0EvidenceMode)",
        "strict-rt0=rtp-playout-timestamp-only",
        "reference: null",
        "web_rtc_estimated_playout_timestamp",
    ] {
        assert!(
            APP.contains(marker),
            "strict RT0 A/V-sync fail-closed contract is missing marker: {marker}"
        );
    }
}

#[test]
fn prepared_livekit_interrupt_bypasses_http_roundtrip_on_the_media_stop_path() {
    let interrupt = APP
        .split("const performInterruptAvatar = async")
        .nth(1)
        .expect("canonical STOP implementation must exist");
    assert!(
        APP.contains("const interruptAvatar = (recordEvidence = true)")
            && APP.contains("if (interruptOperation) return interruptOperation"),
        "every STOP attempt must pass the same single-flight gate"
    );
    let stop_confirmation = APP
        .split_once("const confirmCanonicalStop")
        .and_then(|(_, tail)| tail.split_once("const performInterruptAvatar"))
        .map(|(confirmation, _)| confirmation)
        .expect("canonical STOP proof helper must exist");
    assert!(
        stop_confirmation
            .contains("await api<unknown>(\"/api/avatar/interrupt\", sessionEndRequest())")
            && stop_confirmation.contains("acknowledgement.ok !== true")
            && stop_confirmation.contains("throw new Error(\"CANONICAL_STOP_UNCONFIRMED\")"),
        "HTTP success alone cannot serve as private Echo STOP acknowledgement"
    );
    let private_stop = interrupt
        .split_once("if (serverEchoStopAvailable())")
        .and_then(|(_, tail)| tail.split_once("if (providerStopRequired"))
        .map(|(branch, _)| branch)
        .expect("private Echo STOP must retain its dedicated server path");
    let confirm = private_stop
        .find("await confirmCanonicalStop();")
        .expect("private Echo STOP must wait for affirmative server proof");
    let observe = private_stop
        .find("observeConfirmedStop();")
        .expect("private Echo STOP must initiate observation after proof");
    assert!(
        confirm < observe,
        "do not observe a confirmed STOP before the server"
    );
    for marker in [
        "activeClientControl?.prepared_interrupt",
        "const fastProviderStop",
        "dispatchClientCommand(preparedInterrupt)",
        "const canonicalStop",
    ] {
        assert!(
            interrupt.contains(marker),
            "immediate provider STOP contract is missing marker: {marker}"
        );
    }
    let dispatch = interrupt
        .find("dispatchClientCommand(preparedInterrupt)")
        .expect("prepared STOP dispatch must exist");
    let canonical = interrupt
        .find("const canonicalStop")
        .expect("canonical cancellation must remain present");
    assert!(
        dispatch < canonical,
        "provider media STOP must be dispatched before waiting on canonical cancellation"
    );
}

#[test]
fn browser_silence_is_diagnostic_only_and_does_not_fake_provider_ack() {
    assert!(APP.contains("\"browser_audio_tail_observed\""));
    assert!(APP.contains("!avatarAudio.muted && !video.muted"));
    assert!(APP.contains("voice.audibleDurationMillis >= 500"));
    let tail = APP.find("browser_audio_tail_observed").unwrap();
    let trigger = APP.find("voice.playbackRecoveryTriggered = true").unwrap();
    let post = APP[trigger..]
        .find("postMediaEvidence(\"browser_audio_tail_observed\"")
        .unwrap();
    assert!(tail > 0 && post > 0);
    assert!(
        APP.contains("providerPlaybackDone"),
        "canonical ACK must remain distinct"
    );
}

#[test]
fn av_sync_tries_native_receiver_without_synthesizing_timestamps() {
    for marker in [
        "const readLiveKitTrackPlayout",
        "receiver.getStats()",
        "sdkReport.call(track)",
        "if (candidate.timestamp !== null) return candidate",
        "return best",
        "estimatedPlayoutTimestamp",
        "strict-rt0=rtp-playout-timestamp-only",
    ] {
        assert!(
            APP.contains(marker),
            "real AV stats fallback missing: {marker}"
        );
    }
}
