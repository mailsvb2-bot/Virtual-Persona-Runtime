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

/// Reviewed baseline expressiveness, not an inferred psychological state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechExpression {
    Restrained,
    Warm,
    Expressive,
}

impl SpeechExpression {
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Restrained => "restrained",
            Self::Warm => "warm",
            Self::Expressive => "expressive",
        }
    }

    #[must_use]
    pub const fn instruction(self) -> &'static str {
        match self {
            Self::Restrained => "Speak calmly and clearly, with restrained natural intonation.",
            Self::Warm => "Speak warmly, with natural conversational intonation.",
            Self::Expressive => "Use lively, natural intonation appropriate to the words.",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeechPerformance {
    pub pace: Option<SpeechPace>,
    pub expression: Option<SpeechExpression>,
}

/// A borrowed parameter binding, not a provider or execution authority.
/// Its descriptor and all operations delegate to the already selected TTS.
pub struct PacedTts<'a> {
    provider: &'a dyn TtsPort,
    performance: SpeechPerformance,
}

impl<'a> PacedTts<'a> {
    #[must_use]
    pub const fn new(provider: &'a dyn TtsPort, pace: Option<SpeechPace>) -> Self {
        Self::with_performance(
            provider,
            SpeechPerformance {
                pace,
                expression: None,
            },
        )
    }

    #[must_use]
    pub const fn with_performance(
        provider: &'a dyn TtsPort,
        performance: SpeechPerformance,
    ) -> Self {
        Self {
            provider,
            performance,
        }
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
        self.provider
            .synthesize_with_performance(request, self.performance, cancellation, sink)
    }
}
