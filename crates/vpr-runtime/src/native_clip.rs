//! Native audio/video clips use the same provider operation gate as avatar rendering.
use crate::{ActiveTurn, ProviderExecutionError, ProviderOperation, RuntimeDenyReason};
use vpr_integration::{MAX_NATIVE_CLIP_BYTES, NativeClip, NativeClipPort};

impl ActiveTurn {
    /// Generate a private, bounded audiovisual clip, not an authorized realtime publication.
    /// # Errors
    /// Denies invalid input, stale authority, unconfirmed accounting or provider failures.
    pub fn execute_native_clip(
        &self,
        provider: &dyn NativeClipPort,
        prompt: &str,
    ) -> Result<NativeClip, ProviderExecutionError> {
        if prompt.trim().is_empty() || prompt.chars().count() > 2_000 {
            return Err(RuntimeDenyReason::EgressDenied.into());
        }
        let permit = self.issue_provider_operation(ProviderOperation::Avatar, &provider.descriptor())?;
        let clip = permit.dispatch_accounted(
            |cancellation| provider.generate(prompt, cancellation),
            |clip| &clip.usage,
        )?;
        if clip.mp4.len() > MAX_NATIVE_CLIP_BYTES
            || clip.mp4.get(4..8) != Some(b"ftyp")
        {
            return Err(RuntimeDenyReason::EgressDenied.into());
        }
        Ok(clip)
    }
}
