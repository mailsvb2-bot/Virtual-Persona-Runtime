//! Native audio/video clips use the same provider operation gate as avatar rendering.
use crate::{ActiveTurn, ProviderExecutionError, ProviderOperation, RuntimeDenyReason};
use vpr_integration::{
    NativeClip, NativeClipPort, ProviderError, ProviderErrorKind, has_native_av_tracks,
};

fn denied() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::PolicyDenied,
        retryable: false,
    }
}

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
        let reservation = permit
            .reservation
            .as_ref()
            .ok_or(RuntimeDenyReason::EgressDenied)?;
        let operation = reservation
            .operation_id()
            .ok_or(RuntimeDenyReason::EgressDenied)?;
        let job = provider
            .reserved_job_identity(operation)
            .ok_or(RuntimeDenyReason::EgressDenied)?;
        let clip = permit.dispatch_accounted(
            |cancellation| {
                // Persist the provider's exact job identity before any GPU dispatch.
                reservation.bind_avatar_session(job).map_err(|_| denied())?;
                let result = provider.generate(prompt, cancellation);
                // Even cancelled/failed generation can have a verified STOP.
                // Persist only termination evidence, never infer a final charge.
                if provider.confirmed_job_stop(operation) {
                    reservation.confirm_avatar_stop().map_err(|_| denied())?;
                    provider.acknowledge_durable_stop(operation)?;
                } else if result.is_ok() {
                    return Err(denied());
                }
                result
            },
            |clip| &clip.usage,
        )?;
        if !has_native_av_tracks(&clip.mp4) {
            return Err(RuntimeDenyReason::EgressDenied.into());
        }
        Ok(clip)
    }
}
