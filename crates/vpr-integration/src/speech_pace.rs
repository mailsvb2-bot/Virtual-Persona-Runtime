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

/// Communicative intent selected by the same LLM that writes the spoken reply.
/// It describes delivery, never the listener's psychological state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechIntent {
    Neutral,
    Empathetic,
    Joyful,
    Serious,
    Reflective,
    Playful,
}

impl SpeechIntent {
    #[must_use]
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "neutral" => Some(Self::Neutral),
            "empathetic" => Some(Self::Empathetic),
            "joyful" => Some(Self::Joyful),
            "serious" => Some(Self::Serious),
            "reflective" => Some(Self::Reflective),
            "playful" => Some(Self::Playful),
            _ => None,
        }
    }

    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Empathetic => "empathetic",
            Self::Joyful => "joyful",
            Self::Serious => "serious",
            Self::Reflective => "reflective",
            Self::Playful => "playful",
        }
    }

    #[must_use]
    pub const fn instruction(self) -> &'static str {
        match self {
            Self::Neutral => "Use a neutral conversational delivery.",
            Self::Empathetic => "Speak gently and attentively, without theatrical sadness.",
            Self::Joyful => "Sound pleased and bright, without shouting.",
            Self::Serious => "Speak clearly and soberly, without theatrical emphasis.",
            Self::Reflective => "Use a thoughtful cadence and natural pauses.",
            Self::Playful => "Use subtle lightness and conversational humor.",
        }
    }

    #[must_use]
    pub const fn expression(self, baseline: SpeechExpression) -> SpeechExpression {
        match (self, baseline) {
            (Self::Serious | Self::Reflective, _) => SpeechExpression::Restrained,
            (Self::Empathetic, SpeechExpression::Expressive) => SpeechExpression::Warm,
            (_, baseline) => baseline,
        }
    }
}

/// Linguistic delivery cue, not a classification of a person's emotions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhraseContour {
    Statement,
    Question,
    Emphasis,
    Continuation,
}

impl PhraseContour {
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let tail = text.trim_end_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '"' | '»' | '”' | ')' | ']')
        });
        if tail.ends_with('?') || tail.ends_with("?!") || tail.ends_with("!?") {
            Self::Question
        } else if tail.ends_with('!') {
            Self::Emphasis
        } else if tail.ends_with([',', ';', ':', '—', '…']) {
            Self::Continuation
        } else {
            Self::Statement
        }
    }

    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Statement => "statement",
            Self::Question => "question",
            Self::Emphasis => "emphasis",
            Self::Continuation => "continuation",
        }
    }

    #[must_use]
    pub const fn instruction(self) -> &'static str {
        match self {
            Self::Statement => "Use a natural statement cadence.",
            Self::Question => "Use a natural questioning contour, not exaggerated pitch.",
            Self::Emphasis => "Give the words a clear, controlled emphasis without shouting.",
            Self::Continuation => "Leave the cadence open for the following clause.",
        }
    }
}

/// A borrowed parameter binding, not a provider or execution authority.
/// Its descriptor and all operations delegate to the already selected TTS.
pub struct PacedTts<'a> {
    provider: &'a dyn TtsPort,
    performance: SpeechPerformance,
    intent: Option<SpeechIntent>,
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
            intent: None,
        }
    }

    #[must_use]
    pub const fn with_intent(mut self, intent: Option<SpeechIntent>) -> Self {
        self.intent = intent;
        self
    }
}

impl TtsPort for PacedTts<'_> {
    fn delivery_intent(&self) -> Option<SpeechIntent> {
        self.intent
    }

    fn descriptor(&self) -> ProviderDescriptor {
        self.provider.descriptor()
    }

    fn synthesize(
        &self,
        request: &TtsRequest,
        cancellation: &dyn CancellationProbe,
        sink: &mut dyn GeneratedAudioSink,
    ) -> Result<UsageEvidence, ProviderError> {
        self.provider.synthesize_with_intent(
            request,
            self.performance,
            self.intent,
            cancellation,
            sink,
        )
    }
}

#[cfg(test)]
mod contour_tests {
    use super::PhraseContour;

    #[test]
    fn contour_follows_spoken_punctuation() {
        assert_eq!(PhraseContour::from_text("Да."), PhraseContour::Statement);
        assert_eq!(
            PhraseContour::from_text("«Правда?!»"),
            PhraseContour::Question
        );
        assert_eq!(
            PhraseContour::from_text("Отлично!"),
            PhraseContour::Emphasis
        );
        assert_eq!(
            PhraseContour::from_text("Во-первых,"),
            PhraseContour::Continuation
        );
    }
}
