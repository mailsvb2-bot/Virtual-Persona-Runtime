use super::{OFFICIAL_SPEECH_SAMPLE_RATE_HZ, SPEECH_SAMPLE_RATE_RANGE_HZ, invalid_response};
use vpr_integration::{AudioInput, PcmSampleFormat, ProviderError};

// The official path expects the same clock as its raw PCM contract. Do not
// impose this on compatible bridges with their own bounded audio clock.
pub(super) fn decode_provider_wav(
    bytes: &[u8],
    official: bool,
) -> Result<AudioInput, ProviderError> {
    let audio = decode_pcm_wav(bytes)?;
    if official && (audio.sample_rate_hz != OFFICIAL_SPEECH_SAMPLE_RATE_HZ || audio.channels != 1) {
        return Err(invalid_response());
    }
    Ok(audio)
}

pub(super) fn decode_pcm_wav(bytes: &[u8]) -> Result<AudioInput, ProviderError> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(invalid_response());
    }
    let declared_size = u32::from_le_bytes(bytes[4..8].try_into().map_err(|_| invalid_response())?);
    if usize::try_from(declared_size).ok() != Some(bytes.len() - 8) {
        return Err(invalid_response());
    }
    let mut offset = 12_usize;
    let mut format = None;
    let mut pcm = None;
    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            return Err(invalid_response());
        }
        let id = &bytes[offset..offset + 4];
        let chunk_size = usize::try_from(u32::from_le_bytes(
            bytes[offset + 4..offset + 8]
                .try_into()
                .map_err(|_| invalid_response())?,
        ))
        .map_err(|_| invalid_response())?;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(chunk_size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(invalid_response)?;
        if id == b"fmt " {
            if format.is_some() || chunk_size < 16 {
                return Err(invalid_response());
            }
            let audio_format = u16::from_le_bytes(
                bytes[data_start..data_start + 2]
                    .try_into()
                    .map_err(|_| invalid_response())?,
            );
            let channels = u16::from_le_bytes(
                bytes[data_start + 2..data_start + 4]
                    .try_into()
                    .map_err(|_| invalid_response())?,
            );
            let sample_rate = u32::from_le_bytes(
                bytes[data_start + 4..data_start + 8]
                    .try_into()
                    .map_err(|_| invalid_response())?,
            );
            let bits_per_sample = u16::from_le_bytes(
                bytes[data_start + 14..data_start + 16]
                    .try_into()
                    .map_err(|_| invalid_response())?,
            );
            let byte_rate = u32::from_le_bytes(
                bytes[data_start + 8..data_start + 12]
                    .try_into()
                    .map_err(|_| invalid_response())?,
            );
            let block_align = u16::from_le_bytes(
                bytes[data_start + 12..data_start + 14]
                    .try_into()
                    .map_err(|_| invalid_response())?,
            );
            // S16 PCM frames and the byte clock must describe the same audio.
            if audio_format != 1
                || channels == 0
                || !SPEECH_SAMPLE_RATE_RANGE_HZ.contains(&sample_rate)
                || bits_per_sample != 16
                || channels.checked_mul(2) != Some(block_align)
                || sample_rate.checked_mul(u32::from(block_align)) != Some(byte_rate)
            {
                return Err(invalid_response());
            }
            format = Some((sample_rate, channels));
        } else if id == b"data" {
            if pcm.is_some() {
                return Err(invalid_response());
            }
            pcm = Some(&bytes[data_start..data_end]);
        }
        offset = data_end
            .checked_add(chunk_size % 2)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(invalid_response)?;
    }
    let (sample_rate_hz, channels) = format.ok_or_else(invalid_response)?;
    let audio = AudioInput {
        pcm: pcm.ok_or_else(invalid_response)?.to_vec(),
        sample_rate_hz,
        channels,
        sample_format: PcmSampleFormat::S16Le,
    };
    if !audio.is_well_formed() {
        return Err(invalid_response());
    }
    Ok(audio)
}
