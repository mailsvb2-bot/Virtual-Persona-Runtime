//! Joint audio/video generation is not a realtime avatar or a TTS adapter.
use crate::{CancellationProbe, ProviderDescriptor, ProviderError, UsageEvidence};

pub const MAX_NATIVE_CLIP_BYTES: usize = 32 * 1024 * 1024;

pub struct NativeClip {
    pub mp4: Vec<u8>,
    pub usage: UsageEvidence,
}

pub trait NativeClipPort: Send + Sync {
    fn descriptor(&self) -> ProviderDescriptor;

    /// Exact provider job identity for the reserved operation, before dispatch.
    /// Unsupported adapters fail closed instead of inventing a session identity.
    fn reserved_job_identity(&self, _operation_id: &str) -> Option<&str> {
        None
    }

    /// True only after authoritative termination of this exact reserved job.
    /// A failed generation may still have verified STOP; a timeout alone is not proof.
    fn confirmed_job_stop(&self, _operation_id: &str) -> bool {
        false
    }

    /// Release provider-side recovery state only after the canonical STOP is durable.
    /// # Errors
    /// Denies cleanup that cannot be attributed to the exact operation.
    fn acknowledge_durable_stop(&self, _operation_id: &str) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Generate one bounded clip from a reviewed persona's approved reference workflow.
    /// # Errors
    /// Denies cancelled operations, invalid media and unavailable providers.
    fn generate(
        &self,
        prompt: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<NativeClip, ProviderError>;
}

// Validate ISO BMFF box boundaries and require distinct sound and video tracks.
// This checks container structure, not decoded fidelity or human playout.
#[must_use]
pub fn has_native_av_tracks(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_NATIVE_CLIP_BYTES || bytes.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let Some(top) = boxes(bytes) else {
        return false;
    };
    let mut audio = false;
    let mut video = false;
    for (kind, body) in top {
        if kind != b"moov" {
            continue;
        }
        let Some(tracks) = boxes(body) else {
            return false;
        };
        for (kind, track) in tracks {
            if kind != b"trak" {
                continue;
            }
            let Some(children) = boxes(track) else {
                return false;
            };
            for (kind, media) in children {
                if kind != b"mdia" {
                    continue;
                }
                let Some(fields) = boxes(media) else {
                    return false;
                };
                for (kind, handler) in fields {
                    if kind == b"hdlr" {
                        audio |= handler.get(8..12) == Some(b"soun");
                        video |= handler.get(8..12) == Some(b"vide");
                    }
                }
            }
        }
    }
    audio && video
}

type Mp4Box<'a> = (&'a [u8], &'a [u8]);

fn boxes(mut bytes: &[u8]) -> Option<Vec<Mp4Box<'_>>> {
    let mut result = Vec::new();
    while !bytes.is_empty() {
        if result.len() >= 4096 {
            return None;
        }
        let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?);
        let kind = bytes.get(4..8)?;
        let (size, header) = match size {
            0 => (bytes.len(), 8),
            1 => (
                usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?,
                16,
            ),
            value => (usize::try_from(value).ok()?, 8),
        };
        if size < header || size > bytes.len() {
            return None;
        }
        result.push((kind, bytes.get(header..size)?));
        bytes = bytes.get(size..)?;
    }
    Some(result)
}
