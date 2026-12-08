use super::{LabError, LabSessionAudience, OwnerLabEngine, map_provider_execution};
use vpr_integration::{AudioInput, NativeClip, NativeClipPort, PcmSampleFormat};
use vpr_runtime::TurnInterruptHandle;

impl OwnerLabEngine {
    /// Recognize owner microphone input through the canonical authorized STT turn.
    /// # Errors
    /// Rejects invalid audio, missing STT or stale owner authority.
    pub fn native_clip_transcribe(
        &mut self,
        identity: (&str, u64),
        pcm: Vec<u8>,
        register_interrupt: impl FnOnce(TurnInterruptHandle),
    ) -> Result<String, LabError> {
        if self.session_audience != Some(LabSessionAudience::Owner)
            || self.reviewed_persona_binding() != Some(identity)
            || self.avatar.is_some()
            || !self.egress_enabled
            || self.stt.is_none()
        {
            return Err(LabError::InvalidState);
        }
        if pcm.is_empty() || pcm.len() > 960_000 || pcm.len() % 2 != 0 {
            return Err(LabError::InvalidInput);
        }
        let turn = self.new_turn()?;
        register_interrupt(turn.interrupt_handle());
        let stt = self.stt.as_ref().ok_or(LabError::InvalidState)?;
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
            return Err(super::voice::terminalize_failed_turn(
                &turn,
                LabError::SpeechNotRecognized,
            ));
        }
        turn.begin_output().map_err(LabError::Runtime)?;
        turn.complete().map_err(LabError::Runtime)?;
        Ok(transcript.text)
    }

    /// Respond to an owner question using canonical Persona memory and LLM,
    /// then render that response through the selected accounted clip adapter.
    /// The text turn and clip turn have separate completion semantics.
    /// # Errors
    /// Denies stale identity, missing authority, cancellation or provider failure.
    pub fn native_clip_dialogue(
        &mut self,
        provider: &dyn NativeClipPort,
        identity: (&str, u64),
        question: &str,
        accounting: &dyn vpr_runtime::ProviderAccounting,
        mut register_interrupt: impl FnMut(TurnInterruptHandle),
    ) -> Result<NativeClip, LabError> {
        if self.session_audience != Some(LabSessionAudience::Owner)
            || self.reviewed_persona_binding() != Some(identity)
            || self.avatar.is_some()
            || !self.egress_enabled
        {
            return Err(LabError::InvalidState);
        }
        let answer = self.text_turn(question, &mut register_interrupt)?;
        self.native_clip_preview(
            provider,
            identity.0,
            identity.1,
            &answer.reply,
            accounting,
            register_interrupt,
        )
    }

    /// Generate an owner-only native audiovisual preview using the active canonical session.
    /// # Errors
    /// Rejects visitors, unreviewed identities, stale bindings and revoked turns.
    pub fn native_clip_preview(
        &mut self,
        provider: &dyn NativeClipPort,
        persona_id: &str,
        persona_version: u64,
        prompt: &str,
        accounting: &dyn vpr_runtime::ProviderAccounting,
        register_interrupt: impl FnOnce(TurnInterruptHandle),
    ) -> Result<NativeClip, LabError> {
        if self.session_audience != Some(LabSessionAudience::Owner)
            || self.reviewed_persona_binding() != Some((persona_id, persona_version))
            || self.avatar.is_some()
            || !self.egress_enabled
        {
            return Err(LabError::InvalidState);
        }
        let turn = self.new_turn()?;
        register_interrupt(turn.interrupt_handle());
        let clip = turn
            .execute_native_clip(provider, prompt, accounting)
            .map_err(map_provider_execution)?;
        turn.begin_output().map_err(LabError::Runtime)?;
        turn.complete().map_err(LabError::Runtime)?;
        Ok(clip)
    }
}
