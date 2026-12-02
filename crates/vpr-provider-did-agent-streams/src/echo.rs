use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use vpr_integration::{CancellationProbe, ProviderError, RealtimeAvatarPcmStream};

/// Server-owned D-ID Echo transport. Implementation must synthesize speech
/// through a backend-only TTS path and send PCM/WAV on did.audio-stream with
/// D-ID's `echo_token`. No `echo_token` or speech command may reach browser JS.
///
/// The adapter remains disabled until a concrete backend sender is supplied.
pub trait DidEchoBackend: Send + Sync {
    /// Connects the private Echo sender before the viewer receives the session.
    ///
    /// # Errors
    /// Rejects unverified credentials, unavailable `LiveKit` or cancellation.
    fn open(
        &self,
        session_id: &str,
        session_url: &str,
        echo_token: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError>;

    /// Sends backend-generated speech through the authorized Echo sender only.
    ///
    /// # Errors
    /// Rejects revoked/unavailable sessions, TTS failures or cancellation.
    fn speak(
        &self,
        session_id: &str,
        text: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError>;

    /// Publishes audio from an already-authorized canonical TTS operation.
    /// No further synthesis or provider selection happens inside Echo.
    ///
    /// # Errors
    /// Fails closed unless the backend implements private PCM publication.
    fn speak_pcm(
        &self,
        _session_id: &str,
        _pcm: &[u8],
        _sample_rate_hz: u32,
        _channels: u16,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        Err(super::unavailable())
    }

    /// Whether this concrete private publisher accepts one incremental PCM16
    /// utterance. Advertise only after an implementation actually supports it.
    fn supports_pcm_stream(&self) -> bool {
        false
    }

    /// Opens a bounded private PCM16 stream after canonical TTS and avatar permits.
    ///
    /// # Errors
    /// Returns unavailable unless the concrete sender implements native streaming.
    fn open_pcm_stream(
        &self,
        _session_id: &str,
        _sample_rate_hz: u32,
        _channels: u16,
        _cancellation: &dyn CancellationProbe,
    ) -> Result<Box<dyn RealtimeAvatarPcmStream>, ProviderError> {
        Err(super::unavailable())
    }

    /// Cancels current Echo playback without closing the private `LiveKit` room.
    /// An implementation must send did.interrupt and drop pending utterances;
    /// it must not publish any new audio as part of STOP.
    ///
    /// # Errors
    /// Defaults to unavailable until the backend can confirm STOP.
    fn interrupt(&self, _session_id: &str) -> Result<(), ProviderError> {
        Err(super::unavailable())
    }

    /// Fences the server-owned Echo audio publisher and closes its connection.
    ///
    /// # Errors
    /// Rejects failures to stop the sender; cleanup must never be assumed.
    fn stop(&self, session_id: &str) -> Result<(), ProviderError>;

    /// True only if this backend can prove the sender is not registered.
    /// Unknown backends conservatively retain identities after failed OPEN.
    /// This checks the existing private worker map, not a new authority path.
    ///
    /// # Errors
    /// Rejects an unavailable or poisoned backend worker registry.
    fn sender_definitely_absent(&self, _session_id: &str) -> Result<bool, ProviderError> {
        Ok(false)
    }

    /// Release the private, already-fenced sender after canonical close.
    /// STOP can be issued earlier than close; it must remain idempotent until
    /// the final teardown has consumed its original acknowledgement.
    ///
    /// # Errors
    /// Reports a failure to release the private sender; cleanup is never assumed.
    fn forget(&self, _session_id: &str) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// Registrations are server-private; ids are opaque and no publisher grant is
/// copied into `RealtimeAvatarSession` or serialized into `LabSignalBundle`.
#[derive(Default)]
pub(crate) struct DidEchoRegistry {
    sessions: Mutex<HashSet<String>>,
    // Weak entries avoid retaining a lock per historical sender indefinitely.
    // Only the same session ID is serialized; a stalled STOP cannot hold the
    // registry-wide session lock or block another session's teardown.
    stop_locks: Mutex<HashMap<String, Weak<Mutex<()>>>>,
}

impl DidEchoRegistry {
    /// Reserves the vendor identity, opens the private sender, and aborts it
    /// if authority was revoked while the transport was being established.
    /// The cancellation and cleanup are one adapter-level invariant; no
    /// viewer token is exposed until this operation returns successfully.
    pub(crate) fn open_session(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
        url: &str,
        echo_token: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        // Recheck at the registry boundary: revocation can race the caller's
        // final CREATE check, and a revoked visitor must not reserve or open
        // another private Echo sender. The backend checks cancellation too.
        if cancellation.is_cancelled() {
            return Err(super::cancelled());
        }
        // Serialize OPEN with STOP/interrupt for this identity. Otherwise a
        // concurrent STOP could forget the reservation while backend.open is
        // still connecting, leaving a live untracked publisher after OPEN.
        let session_lock = self.session_stop_lock(id)?;
        let _guard = session_lock.lock().map_err(|_| super::invalid_response())?;
        self.insert(id)?;
        // A revoke can land while the identity reservation lock is acquired.
        // No private transport exists yet, so release this reservation and
        // deny without invoking the backend on that path.
        if cancellation.is_cancelled() {
            self.remove(id)?;
            return Err(super::cancelled());
        }
        if let Err(error) = backend.open(id, url, echo_token, cancellation) {
            // Concrete workers may fail before a sender is ever registered.
            // Release that reservation only when the existing worker map
            // proves absence; otherwise retain the STOP identity on failure.
            // An unavailable worker registry is NOT proof that OPEN created no
            // sender. Attempt bounded STOP even when the absence probe fails;
            // retain the identity if STOP cannot be confirmed.
            if matches!(backend.sender_definitely_absent(id), Ok(true)) {
                self.remove(id)?;
            } else {
                let _ = self.close_session_locked(backend, id);
            }
            return Err(error);
        }
        if cancellation.is_cancelled() {
            // Revocation after OPEN must never discard an unconfirmed sender.
            self.close_session_locked(backend, id)?;
            return Err(super::cancelled());
        }
        Ok(())
    }

    /// Sends no audio. Only registered private Echo sender sessions may STOP.
    pub(crate) fn interrupt_session(
        &self,
        backend: Option<&dyn DidEchoBackend>,
        id: &str,
    ) -> Result<(), ProviderError> {
        let backend = backend.ok_or_else(super::unavailable)?;
        // An interrupt must not overtake final STOP or reach a sender after
        // teardown. Share the same per-session serialization as close_session.
        let session_lock = self.session_stop_lock(id)?;
        let _guard = session_lock.lock().map_err(|_| super::invalid_response())?;
        if !self.contains(id)? {
            return Err(super::unavailable());
        }
        backend.interrupt(id)
    }

    pub(crate) fn insert(&self, id: &str) -> Result<(), ProviderError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| super::invalid_response())?;
        // Every Echo session has its own distinct private publisher grant.
        // Duplicate vendor session identities must never silently re-use one.
        if id.is_empty() || sessions.len() >= 256 || sessions.contains(id) {
            return Err(super::invalid_response());
        }
        sessions.insert(id.to_owned());
        Ok(())
    }

    /// Canonical finalizer: STOP acknowledgement is preserved until the
    /// publisher is forgotten, including when interrupt ran earlier.
    #[cfg(test)]
    pub(crate) fn close_session(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
    ) -> Result<(), ProviderError> {
        let stop_lock = self.session_stop_lock(id)?;
        let _stop_guard = stop_lock.lock().map_err(|_| super::invalid_response())?;
        self.close_session_locked(backend, id)
    }

    // Caller owns the per-session fence; OPEN must not recursively lock it.
    pub(super) fn close_session_locked(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
    ) -> Result<(), ProviderError> {
        // Recheck AFTER acquiring the per-session lock: a concurrent caller
        // may already have received STOP, forgotten and removed this sender.
        if !self.contains(id)? {
            return Ok(());
        }
        // Failed or uncertain STOP keeps the identity for a later retry.
        // Never hold the global registry lock across provider network I/O.
        backend.stop(id)?;
        backend.forget(id)?;
        self.remove(id)
    }

    /// Acquire the canonical per-sender egress fence. STOP and interrupt
    /// share this lock so no late interrupt can follow a confirmed STOP.
    pub(super) fn session_stop_lock(&self, id: &str) -> Result<Arc<Mutex<()>>, ProviderError> {
        let stop_lock = {
            let mut locks = self
                .stop_locks
                .lock()
                .map_err(|_| super::invalid_response())?;
            // Bound the map to currently active callers, not historical IDs.
            locks.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = locks.get(id).and_then(Weak::upgrade) {
                existing
            } else {
                let fresh = Arc::new(Mutex::new(()));
                locks.insert(id.to_owned(), Arc::downgrade(&fresh));
                fresh
            }
        };
        Ok(stop_lock)
    }

    pub(crate) fn contains(&self, id: &str) -> Result<bool, ProviderError> {
        Ok(self
            .sessions
            .lock()
            .map_err(|_| super::invalid_response())?
            .contains(id))
    }

    pub(crate) fn remove(&self, id: &str) -> Result<(), ProviderError> {
        self.sessions
            .lock()
            .map_err(|_| super::invalid_response())?
            .remove(id);
        Ok(())
    }
}
