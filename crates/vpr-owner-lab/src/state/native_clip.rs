use super::voice::{terminalize_failed_turn, terminalize_provider_error};
use super::{LabError, LabSessionAudience, OwnerLabEngine};
use vpr_integration::{AudioInput, NativeClip, NativeClipPort, PcmSampleFormat};
use vpr_runtime::TurnInterruptHandle;

/// Input modalities for the same owner audiovisual turn.
pub enum NativeClipInput<'a> {
    Preview(&'a str),
    Dialogue(&'a str),
    Voice(Vec<u8>),
}

impl OwnerLabEngine {
    /// Generate a private audiovisual response in one canonical turn.
    /// # Errors
    /// Denies stale authority, invalid input, cancellation or provider failure.
    pub fn native_clip_turn(
        &mut self,
        provider: &dyn NativeClipPort,
        identity: (&str, u64),
        input: NativeClipInput<'_>,
        accounting: std::sync::Arc<dyn vpr_runtime::ProviderAccounting>,
        register_interrupt: impl FnOnce(TurnInterruptHandle),
    ) -> Result<NativeClip, LabError> {
        if self.session_audience != Some(LabSessionAudience::Owner)
            || self.reviewed_persona_binding() != Some(identity)
            || self.avatar.is_some()
            || !self.egress_enabled
        {
            return Err(LabError::InvalidState);
        }
        let turn = self
            .new_turn()?
            .with_turn_accounting(accounting)
            .map_err(|reason| LabError::Runtime(reason.reason_code()))?;
        register_interrupt(turn.interrupt_handle());
        let (question, dialogue) = match input {
            NativeClipInput::Preview(text) => (text.to_owned(), false),
            NativeClipInput::Dialogue(text) => (text.to_owned(), true),
            NativeClipInput::Voice(pcm) => {
                if pcm.is_empty() || pcm.len() > 960_000 || pcm.len() % 2 != 0 {
                    return Err(terminalize_failed_turn(&turn, LabError::InvalidInput));
                }
                let stt = self
                    .stt
                    .as_ref()
                    .ok_or_else(|| terminalize_failed_turn(&turn, LabError::InvalidState))?;
                let (transcript, _) = super::voice_stt::transcribe_voice_audio(
                    &turn,
                    stt.as_ref(),
                    &AudioInput {
                        pcm,
                        sample_rate_hz: 16_000,
                        channels: 1,
                        sample_format: PcmSampleFormat::S16Le,
                    },
                )?;
                if transcript.text.trim().is_empty() {
                    return Err(terminalize_failed_turn(
                        &turn,
                        LabError::SpeechNotRecognized,
                    ));
                }
                (transcript.text, true)
            }
        };
        let generated = if dialogue {
            Some(self.generate_text_on_turn(&turn, &question)?)
        } else {
            None
        };
        let reply = generated
            .as_ref()
            .map_or_else(|| question.clone(), |text| text.reply.clone());
        let clip = turn
            .execute_native_clip(provider, &reply)
            .map_err(|error| terminalize_provider_error(&turn, error))?;
        turn.begin_output().map_err(LabError::Runtime)?;
        turn.complete().map_err(LabError::Runtime)?;
        // A generated MP4 is not a browser playback receipt. Until native
        // clip delivery has an authenticated acknowledgement, do not persist
        // this exchange as spoken or feed it into durable memory.
        Ok(clip)
    }
}
