use super::RealtimeAvatarHandle;
use crate::ActiveSession;
use crate::error::{ProviderExecutionError, RuntimeDenyReason};
use vpr_integration::RealtimeAvatarPort;

impl ActiveSession {
    /// Closes a runtime-issued avatar handle owned by this session.
    ///
    /// Cleanup intentionally remains available after session revoke so remote resources are not
    /// stranded. A failed provider close leaves the handle open for retry.
    ///
    /// # Errors
    /// Returns a runtime denial for cross-session/provider handles or a typed provider failure.
    pub fn close_realtime_avatar(
        &self,
        port: &dyn RealtimeAvatarPort,
        handle: &mut RealtimeAvatarHandle,
    ) -> Result<(), ProviderExecutionError> {
        if handle.session_id != *self.id() || handle.provider != port.descriptor() {
            return Err(ProviderExecutionError::Denied(
                RuntimeDenyReason::InvalidTurnState,
            ));
        }
        if handle.closed {
            return Ok(());
        }
        if !handle.remote_closed {
            port.close_session(&handle.provider_session)
                .map_err(ProviderExecutionError::from)?;
            handle.remote_closed = true;
        }
        if handle.reservation.is_some() {
            // A transport close is not a billing receipt. Keep the durable
            // reservation and retry handle until authenticated settlement.
            return Err(ProviderExecutionError::Denied(
                RuntimeDenyReason::EgressDenied,
            ));
        }
        handle.closed = true;
        Ok(())
    }
}
