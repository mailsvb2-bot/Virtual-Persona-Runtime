//! Browser audio transport payload; no provider credentials or avatar session.
use std::sync::Mutex;

use serde::Serialize;
use vpr_integration::{
    CancellationProbe, GeneratedAudioBuffer, RealtimeAudioOutputEvent, RealtimeOutputPort,
    RealtimeTextOutputEvent, TransportError, TransportErrorKind, TtsPort, TtsRequest,
};
use vpr_runtime::{ActiveTurn, OutputDeliveryHandle};

use super::{
    LabError,
    voice::{terminalize_failed_turn, terminalize_provider_error},
};

#[derive(Clone, Serialize, PartialEq, Eq)]
pub struct BrowserAudio {
    pub pcm: Vec<u8>,
    pub sample_rate_hz: u32,
    pub channels: u16,
}

impl std::fmt::Debug for BrowserAudio {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrowserAudio")
            .field("pcm_bytes", &self.pcm.len())
            .field("sample_rate_hz", &self.sample_rate_hz)
            .field("channels", &self.channels)
            .finish()
    }
}

#[derive(Default)]
struct BrowserAudioPort {
    packet: Mutex<Option<BrowserAudio>>,
}

fn unavailable() -> TransportError {
    TransportError {
        kind: TransportErrorKind::Unavailable,
        retryable: false,
    }
}

impl RealtimeOutputPort for BrowserAudioPort {
    fn send_text(
        &self,
        _event: &RealtimeTextOutputEvent,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), TransportError> {
        Err(unavailable())
    }

    fn send_audio(
        &self,
        event: &RealtimeAudioOutputEvent,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), TransportError> {
        if cancellation.is_cancelled() {
            return Err(TransportError {
                kind: TransportErrorKind::Cancelled,
                retryable: false,
            });
        }
        let mut packet = self.packet.lock().map_err(|_| unavailable())?;
        if packet.is_some()
            || !(8_000..=48_000).contains(&event.sample_rate_hz)
            || !(1..=2).contains(&event.channels)
            || event.pcm.len() > 960_000
        {
            return Err(unavailable());
        }
        *packet = Some(BrowserAudio {
            pcm: event.pcm.clone(),
            sample_rate_hz: event.sample_rate_hz,
            channels: event.channels,
        });
        Err(TransportError {
            kind: TransportErrorKind::DeliveryUncertain,
            retryable: false,
        })
    }
}

/// Synthesizes and stages a canonical PCM delivery without creating an avatar.
/// The returned handle records transport staging, not actual browser playback.
///
/// # Errors
/// Returns a runtime or provider failure when synthesis or delivery is denied.
pub fn synthesize_browser_audio(
    turn: &ActiveTurn,
    tts: &dyn TtsPort,
    phrase: &str,
) -> Result<(OutputDeliveryHandle, BrowserAudio), LabError> {
    let mut audio = GeneratedAudioBuffer::default();
    turn.execute_tts(
        tts,
        &TtsRequest {
            text: phrase.to_owned(),
            locale_hint: Some("ru-RU".to_owned()),
        },
        &mut audio,
    )
    .map_err(|error| terminalize_provider_error(turn, error))?;
    let output = BrowserAudioPort::default();
    let delivery = match turn.deliver_audio(&output, &audio) {
        Ok(handle) | Err(vpr_runtime::OutputDeliveryError::DeliveryUncertain { handle, .. }) => {
            handle
        }
        Err(error) => {
            return Err(terminalize_failed_turn(
                turn,
                LabError::Runtime(error.reason_code()),
            ));
        }
    };
    let packet = output
        .packet
        .into_inner()
        .map_err(|_| terminalize_failed_turn(turn, LabError::Internal))?
        .ok_or_else(|| terminalize_failed_turn(turn, LabError::Internal))?;
    Ok((delivery, packet))
}

// Keep the existing avatar path unchanged; the browser is an alternative
// output transport of the same authorized streaming turn.
type StreamPhraseDelivery = (
    OutputDeliveryHandle,
    Option<super::LabClientCommand>,
    Option<vpr_runtime::RealtimeAudioStageTimings>,
    Option<BrowserAudio>,
);

impl super::OwnerLabEngine {
    /// Opens a reviewed owner session with explicit consent and configured voice providers.
    /// No avatar is allocated.
    /// # Errors
    /// Rejects missing voice providers, authority or consent.
    pub fn start_voice_only(
        &mut self,
        request: super::OwnerLabStartRequest,
    ) -> Result<super::LabSignalBundle, LabError> {
        if self.reviewed_owner_context.is_none()
            || self.stt.is_none()
            || self.llm.is_none()
            || self.tts.is_none()
        {
            return Err(LabError::InvalidState);
        }
        self.start_scoped(
            request,
            super::LabSessionAudience::Owner,
            |_| {},
            super::SessionMode::Voice,
        )
    }

    /// Returns whether the active session owns browser audio rather than an avatar.
    #[must_use]
    pub fn browser_voice_session(&self) -> bool {
        self.session_mode == super::SessionMode::Voice && self.status().session_state == "active"
    }

    pub(super) fn voice_output_available(&self) -> bool {
        self.avatar.is_some()
            || (self.text_egress_enabled
                && self.session_mode == super::SessionMode::Voice
                && self.session_audience == Some(super::LabSessionAudience::Owner)
                && self.tts.is_some())
    }

    pub(super) fn reviewed_speech_performance(&self) -> vpr_integration::SpeechPerformance {
        self.reviewed_owner_context.as_ref().map_or_else(
            vpr_integration::SpeechPerformance::default,
            crate::owner_context::ReviewedOwnerContext::speech_performance,
        )
    }

    pub(super) fn performance_tts(
        &self,
        intent: Option<vpr_integration::SpeechIntent>,
    ) -> Option<vpr_integration::PacedTts<'_>> {
        let mut performance = self.reviewed_speech_performance();
        if let (Some(intent), Some(expression)) = (intent, performance.expression) {
            performance.expression = Some(intent.expression(expression));
        }
        self.tts
            .as_deref()
            .map(|tts| {
                vpr_integration::PacedTts::with_performance(tts, performance).with_intent(intent)
            })
    }

    pub(super) fn deliver_stream_phrase(
        &self,
        turn: &ActiveTurn,
        handle: Option<&vpr_runtime::RealtimeAvatarHandle>,
        phrase: &str,
        intent: Option<vpr_integration::SpeechIntent>,
    ) -> Result<StreamPhraseDelivery, LabError> {
        let paced = self.performance_tts(intent);
        let tts = paced.as_ref().map(|tts| tts as &dyn TtsPort);
        if let Some(handle) = handle {
            let (delivery, command, timings) = super::voice_delivery::deliver_phrase(
                turn,
                self.provider.as_ref(),
                tts,
                handle,
                phrase,
            )?;
            return Ok((delivery, command, timings, None));
        }
        if !self.voice_output_available() {
            return Err(terminalize_failed_turn(turn, LabError::EgressDisabled));
        }
        let tts = tts.ok_or(LabError::InvalidState)?;
        let (delivery, audio) = synthesize_browser_audio(turn, tts, phrase)?;
        Ok((delivery, None, None, Some(audio)))
    }
}
