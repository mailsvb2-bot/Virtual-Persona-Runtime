use std::error::Error;
use vpr_owner_lab::{load_provider_profile, save_provider_profile};

use super::{print_safe_profile, prompt_secret};

#[cfg(windows)]
pub(super) fn set_stt_profile() -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut profile = load_provider_profile()?
        .ok_or("secure VPR profile is missing; configure providers first")?;
    if profile.stt_provider != "deepgram" {
        return Err("set-stt currently supports only the existing Deepgram profile".into());
    }
    println!("Replace ONLY Deepgram API key; D-ID, LLM and TTS are preserved.");
    let key = prompt_secret("New Deepgram API key (hidden): ")?;
    profile.replace_stt_key(key)?;
    save_provider_profile(&profile)?;
    println!("Deepgram credential replaced in Windows Credential Manager.");
    print_safe_profile(&profile);
    Ok(())
}

pub(super) fn clear() -> Result<(), Box<dyn Error + Send + Sync>> {
    vpr_owner_lab::delete_provider_profile()?;
    println!("Secure VPR provider profile cleared.");
    Ok(())
}

/// Explicit operator diagnostic: open the same STT handshake as Owner Lab,
/// without uploading microphone audio or reading Persona data.
pub(super) fn probe_stt() -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::time::Duration;
    use vpr_integration::{CancellationProbe, PcmSampleFormat, SttPort, SttStreamRequest};
    use vpr_provider_deepgram_stt::{DeepgramStt, DeepgramSttConfig};

    struct ProbeCancellation;
    impl CancellationProbe for ProbeCancellation {
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    let profile = load_provider_profile()?
        .ok_or("secure VPR profile is missing; configure providers first")?;
    if profile.stt_provider != "deepgram" {
        return Err("probe-stt currently supports the existing Deepgram profile only".into());
    }
    if profile.stt_endpoint != "https://api.deepgram.com/v1/listen" {
        return Err("probe-stt requires the canonical Deepgram endpoint".into());
    }
    let provider = DeepgramStt::new(
        DeepgramSttConfig::new(
            profile.stt_endpoint,
            profile.stt_api_key.trim(),
            profile.stt_model,
        )
        .with_timeout(Duration::from_secs(15)),
    )
    .map_err(|error| vpr_runtime::provider_reason_code(error.kind).as_str())?;
    let request = SttStreamRequest {
        sample_rate_hz: 16_000,
        channels: 1,
        sample_format: PcmSampleFormat::S16Le,
        locale_hint: Some("ru-RU".to_owned()),
    };
    println!("Probing Deepgram STT WebSocket using stored credentials; no audio is uploaded.");
    let stream = provider
        .open_stream(&request, &ProbeCancellation)
        .map_err(|error| vpr_runtime::provider_reason_code(error.kind).as_str())?;
    drop(stream);
    println!("STT_PROBE_OK: Deepgram accepted the WebSocket handshake.");
    Ok(())
}
