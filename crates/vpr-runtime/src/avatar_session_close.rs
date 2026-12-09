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
            if reservation.confirmed_charge()?.is_none() {
                // Persist confirmed STOP before requesting billing evidence:
                // the receipt endpoint can fail independently of media closure.
                reservation.confirm_avatar_stop()?;
                let evidence = port
                    .closed_session_usage(&handle.provider_session)
                    .map_err(ProviderExecutionError::from)?;
                reservation.settle(&evidence)?;
                // A successfully persisted pending receipt remains reserved.
                // The independent ledger reconciler owns final settlement.
            }
            handle.reservation = None;
        }
        handle.closed = true;
        Ok(())
    }
}

/// Persist remote identity before releasing any transport grants. A revoked
/// or unpersistable allocation must use the existing compensation path.
pub(super) fn accept_created_session(
    port: &dyn RealtimeAvatarPort,
    session: &vpr_integration::RealtimeAvatarSession,
    permit: &crate::provider::ProviderExecutionPermit,
) -> Result<(), ProviderExecutionError> {
    if let Some(reservation) = &permit.reservation
        && let Err(error) = reservation.bind_avatar_session(&session.provider_session_id)
    {
        compensate_cancelled_create(port, session, permit);
        return Err(error.into());
    }
    if vpr_integration::CancellationProbe::is_cancelled(&permit.cancellation) {
        compensate_cancelled_create(port, session, permit);
        return Err(ProviderExecutionError::Denied(
            RuntimeDenyReason::TurnCancelled,
        ));
    }
    Ok(())
}

/// Compensate a late CREATE without inventing a final charge or releasing an
/// unresolved hold. The original owner remains responsible for recovery.
fn compensate_cancelled_create(
    port: &dyn RealtimeAvatarPort,
    session: &vpr_integration::RealtimeAvatarSession,
    permit: &crate::provider::ProviderExecutionPermit,
) {
    if port.close_session(session).is_err() {
        eprintln!("VPR late avatar CREATE compensation: remote STOP unconfirmed");
        return;
    }
    if let Some(reservation) = &permit.reservation {
        let settlement = reservation
            .confirm_avatar_stop()
            .map_err(ProviderExecutionError::from)
            .and_then(|()| {
                port.closed_session_usage(session)
                    .map_err(ProviderExecutionError::from)
            })
            .and_then(|evidence| permit.settle(&evidence));
        if settlement.is_err() {
            eprintln!(
                "VPR late avatar CREATE compensation: settlement unresolved; reserve retained"
            );
        }
    }
}
