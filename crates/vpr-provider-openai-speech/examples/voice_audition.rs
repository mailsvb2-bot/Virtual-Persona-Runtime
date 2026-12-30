//! Operator-only, fixed-text speech audition. No Persona, runtime or playback evidence.
use std::io::{self, Write};
use vpr_integration::{CancellationProbe, GeneratedAudioBuffer, TtsPort, TtsRequest};
use vpr_provider_openai_speech::{OpenAiSpeechConfig, OpenAiSpeechTts};

struct Audition;
impl CancellationProbe for Audition {
    fn is_cancelled(&self) -> bool {
        false
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2
        || args[0] != "--allow-paid-request"
        || !matches!(args[1].as_str(), "marin" | "cedar" | "coral")
    {
        return Err("Usage: voice_audition --allow-paid-request marin|cedar|coral".into());
    }
    let key = std::env::var("OPENAI_API_KEY").map_err(|_| "OPENAI_API_KEY required")?;
    if key.trim().is_empty() {
        return Err("OPENAI_API_KEY required".into());
    }
    let tts = OpenAiSpeechTts::new(
        OpenAiSpeechConfig::new(
            "https://api.openai.com/v1/audio/speech",
            key,
            "gpt-4o-mini-tts",
            &args[1],
        )
        .with_stream_pcm(true),
    )
    .map_err(|err| format!("Speech configuration failed: {:?}", err.kind))?;
    let request = TtsRequest {
        text: include_str!("../../../scripts/rt0_voice_audition_text.txt")
            .trim()
            .to_owned(),
        locale_hint: Some("ru-RU".into()),
    };
    let mut buffer = GeneratedAudioBuffer::default();
    tts.synthesize(&request, &Audition, &mut buffer)
        .map_err(|err| format!("Speech audition failed: {:?}", err.kind))?;
    if buffer.sample_rate_hz() != Some(24_000)
        || buffer.channels() != Some(1)
        || !buffer
            .duration_millis()
            .is_some_and(|duration| (251..=35_000).contains(&duration))
    {
        return Err("Unexpected audition PCM format or duration".into());
    }
    io::stdout()
        .lock()
        .write_all(buffer.pcm())
        .map_err(|_| "Unable to write audition PCM".into())
}
