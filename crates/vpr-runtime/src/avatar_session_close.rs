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
        if let Some(reservation) = &handle.reservation {
            // Transport closure alone cannot settle billing. On receipt or
            // ledger failure retain the handle for a settlement-only retry.
            reservation.confirm_avatar_stop()?;
            if reservation.confirmed_charge()?.is_none() {
                let evidence = port
                    .closed_session_usage(&handle.provider_session)
                    .map_err(ProviderExecutionError::from)?;
                reservation.settle(&evidence)?;
                if reservation.confirmed_charge()?.is_none() {
                    return Err(RuntimeDenyReason::EgressDenied.into());
                }
            }
            handle.reservation = None;
        }
        handle.closed = true;
        Ok(())
    }
}
