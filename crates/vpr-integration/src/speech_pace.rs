use super::{
    CancellationProbe, GeneratedAudioSink, ProviderDescriptor, ProviderError, TtsPort, TtsRequest,
    UsageEvidence,
};

/// Explicit, provider-neutral speech pace. No provider credentials or model identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechPace {
    Deliberate,
    Natural,
    Brisk,
}

impl SpeechPace {
    #[must_use]
    pub const fn multiplier(self) -> f32 {
        match self {
            Self::Deliberate => 0.9,
            Self::Natural => 1.0,
            Self::Brisk => 1.1,
        }
    }
}

/// A borrowed parameter binding, not a provider or execution authority.
/// Its descriptor and all operations delegate to the already selected TTS.
pub struct PacedTts<'a> {
    provider: &'a dyn TtsPort,
    pace: Option<SpeechPace>,
}

impl<'a> PacedTts<'a> {
    #[must_use]
    pub const fn new(provider: &'a dyn TtsPort, pace: Option<SpeechPace>) -> Self {
        Self { provider, pace }
    }
}

impl TtsPort for PacedTts<'_> {
    fn descriptor(&self) -> ProviderDescriptor {
        self.provider.descriptor()
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        match self.pace {
            Some(pace) => self
                .provider
                .synthesize_with_pace(request, pace, cancellation, sink),
            None => self.provider.synthesize(request, cancellation, sink),
        }
    }
}
