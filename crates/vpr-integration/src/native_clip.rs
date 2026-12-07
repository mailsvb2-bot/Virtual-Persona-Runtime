//! Joint audio/video generation is not a realtime avatar or a TTS adapter.
use crate::{CancellationProbe, ProviderDescriptor, ProviderError, UsageEvidence};

pub const MAX_NATIVE_CLIP_BYTES: usize = 32 * 1024 * 1024;

pub struct NativeClip {
    pub mp4: Vec<u8>,
    pub usage: UsageEvidence,
}

pub trait NativeClipPort: Send + Sync {
    fn descriptor(&self) -> ProviderDescriptor;

    /// Generate one bounded clip from a reviewed persona's approved reference workflow.
    /// # Errors
    /// Denies cancelled operations, invalid media and unavailable providers.
    fn generate(
        &self,
        prompt: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<NativeClip, ProviderError>;
}
