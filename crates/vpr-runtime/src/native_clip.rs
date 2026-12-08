//! Native audio/video clips use the same provider operation gate as avatar rendering.
use crate::{ActiveTurn, ProviderExecutionError, ProviderOperation, RuntimeDenyReason};
use vpr_integration::{NativeClip, NativeClipPort, has_native_av_tracks};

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
        let permit =
            self.issue_provider_operation(ProviderOperation::Avatar, &provider.descriptor())?;
        if permit.reservation.is_none() {
            return Err(RuntimeDenyReason::EgressDenied.into());
        }
        let clip = permit.dispatch_accounted(
            |cancellation| {
                let clip = provider.generate(prompt, cancellation)?;
                // Native generation returns success only after exact worker
                // quiescence. Persist closure before independent receipt lookup.
                let reservation =
                    permit
                        .reservation
                        .as_ref()
                        .ok_or(vpr_integration::ProviderError {
                            kind: vpr_integration::ProviderErrorKind::PolicyDenied,
                            retryable: false,
                        })?;
                reservation
                    .confirm_avatar_stop()
                    .map_err(|_| vpr_integration::ProviderError {
                        kind: vpr_integration::ProviderErrorKind::PolicyDenied,
                        retryable: false,
                    })?;
                Ok(clip)
            },
            |clip| &clip.usage,
        )?;
        if !has_native_av_tracks(&clip.mp4) {
            return Err(RuntimeDenyReason::EgressDenied.into());
        }
        Ok(clip)
    }
}
