//! Exact-session D-ID V2 closure, called ONLY from the canonical avatar STOP path.
//! An optional destructive DELETE receipt is never evidence of dual-track RTP STOP.
use vpr_integration::{ProviderError, RealtimeAvatarSession};

use super::{DidAgentStreamsAvatar, invalid_response, policy_denied, unavailable};

pub(super) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.trim() == id
        && !matches!(id, "." | "..")
        && id.len() <= 256
        && !id.chars().any(char::is_control)
}

fn exact_session_url(
    adapter: &DidAgentStreamsAvatar,
    session_id: &str,
) -> Result<reqwest::Url, ProviderError> {
    if !valid_session_id(session_id) {
        return Err(invalid_response());
    }
    let mut url = adapter.base_url.clone();
    {
        let mut parts = url.path_segments_mut().map_err(|()| invalid_response())?;
        parts.pop_if_empty();
        parts.extend(["v2", "agents", "sessions"]);
        parts.push(session_id);
    }
    Ok(url)
}

/// Only the canonical provider close path can act on an owned identity.
/// A DELETE receipt never attests remote dual-track RTP termination.
pub(super) fn close_v2(
    adapter: &DidAgentStreamsAvatar,
    session: &RealtimeAvatarSession,
) -> Result<(), ProviderError> {
    if session.provider_resource_id != session.provider_session_id {
        return Err(policy_denied());
    }
    let id = &session.provider_session_id;
    let lock = adapter.echo_sessions.session_stop_lock(id)?;
    let _guard = lock.lock().map_err(|_| invalid_response())?;
    // Legacy direct close callers may hold a session obtained before this
    // lifecycle was installed. Reserve only an authenticated caller's id.
    if !adapter.echo_sessions.contains(id)?
        && !adapter.echo_sessions.local_stopped(id)?
        && !adapter
            .echo_sessions
            .pending_ids()?
            .iter()
            .any(|pending| pending == id)
    {
        adapter.echo_sessions.reserve_allocation(id)?;
    }
    close_owned_locked(adapter, id)
}

pub(super) fn close_owned_locked(
    adapter: &DidAgentStreamsAvatar,
    id: &str,
) -> Result<(), ProviderError> {
    if let Some(backend) = &adapter.echo_backend {
        adapter
            .echo_sessions
            .stop_local_locked(backend.as_ref(), id)?;
    } else {
        adapter.echo_sessions.record_local_absent(id)?;
    }
    if adapter.config.v2_delete_on_close && !adapter.echo_sessions.delete_acknowledged(id)? {
        let response = adapter
            .authorized(adapter.client.delete(exact_session_url(adapter, id)?))
            .send()
            .map_err(|_| unavailable())?;
        if response.status().as_u16() != 204 {
            return Err(unavailable());
        }
        adapter.echo_sessions.record_delete_acknowledged(id)?;
    }
    Err(unavailable())
}

/// Reconcile existing pending allocations before any further CREATE. No new
/// sender can be created as a retry of an unresolved allocation.
pub(super) fn reconcile_pending(adapter: &DidAgentStreamsAvatar) -> Result<(), ProviderError> {
    for id in adapter.echo_sessions.pending_ids()? {
        let lock = adapter.echo_sessions.session_stop_lock(&id)?;
        let _guard = lock.lock().map_err(|_| invalid_response())?;
        let _ = close_owned_locked(adapter, &id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_delete_rejects_dot_segments() {
        let adapter = DidAgentStreamsAvatar::new(super::super::DidAgentStreamsConfig::new(
            "http://127.0.0.1:1",
            "test-key",
            "test-agent",
        ))
        .unwrap();
        for id in [".", "..", "", "bad\nidentity"] {
            assert!(exact_session_url(&adapter, id).is_err());
        }
    }
}
