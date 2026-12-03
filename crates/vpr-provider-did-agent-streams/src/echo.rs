use std::collections::HashMap;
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
#[derive(Clone, Copy, PartialEq, Eq)]
enum EchoSessionState {
    Allocated,
    Active,
    StopPending,
    LocalStopped,
    DeleteAcknowledged,
}

#[derive(Default)]
struct EchoLifecycle {
    sessions: HashMap<String, EchoSessionState>,
    unknown_allocation: bool,
}

#[derive(Default)]
pub(crate) struct DidEchoRegistry {
    lifecycle: Mutex<EchoLifecycle>,
    create_gate: Mutex<()>,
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
    #[cfg(test)]
    pub(crate) fn open_session(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
        url: &str,
        echo_token: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        if cancellation.is_cancelled() {
            return Err(super::cancelled());
        }
        let lock = self.session_stop_lock(id)?;
        let _guard = lock.lock().map_err(|_| super::invalid_response())?;
        self.reserve_allocation(id)?;
        let result = self.open_allocated_locked(backend, id, url, echo_token, cancellation);
        // Registry-only tests do not represent a remote D-ID allocation.
        if self.local_stopped(id)? {
            self.remove(id)?;
        }
        result
    }

    pub(super) fn begin_create(&self) -> Result<std::sync::MutexGuard<'_, ()>, ProviderError> {
        let guard = self.create_gate.lock().map_err(|_| super::unavailable())?;
        let lifecycle = self.lifecycle.lock().map_err(|_| super::unavailable())?;
        if lifecycle.unknown_allocation
            || lifecycle.sessions.len() >= 256
            || lifecycle.sessions.values().any(|state| {
                matches!(
                    state,
                    EchoSessionState::StopPending
                        | EchoSessionState::LocalStopped
                        | EchoSessionState::DeleteAcknowledged
                )
            })
        {
            return Err(super::unavailable());
        }
        Ok(guard)
    }

    pub(super) fn mark_unknown_allocation(&self) -> Result<(), ProviderError> {
        self.lifecycle
            .lock()
            .map_err(|_| super::unavailable())?
            .unknown_allocation = true;
        Ok(())
    }

    pub(super) fn reserve_allocation(&self, id: &str) -> Result<(), ProviderError> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| super::invalid_response())?;
        if id.is_empty() || lifecycle.sessions.len() >= 256 || lifecycle.sessions.contains_key(id) {
            return Err(super::invalid_response());
        }
        lifecycle
            .sessions
            .insert(id.to_owned(), EchoSessionState::Allocated);
        Ok(())
    }

    fn set_state(&self, id: &str, state: EchoSessionState) -> Result<(), ProviderError> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| super::invalid_response())?;
        let entry = lifecycle
            .sessions
            .get_mut(id)
            .ok_or_else(super::invalid_response)?;
        *entry = state;
        Ok(())
    }

    pub(super) fn open_allocated_locked(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
        url: &str,
        echo_token: &str,
        cancellation: &dyn CancellationProbe,
    ) -> Result<(), ProviderError> {
        if cancellation.is_cancelled() {
            self.set_state(id, EchoSessionState::LocalStopped)?;
            return Err(super::cancelled());
        }
        // Mark before calling the backend: failed OPEN can still own a sender.
        self.set_state(id, EchoSessionState::StopPending)?;
        if let Err(error) = backend.open(id, url, echo_token, cancellation) {
            if matches!(backend.sender_definitely_absent(id), Ok(true)) {
                self.set_state(id, EchoSessionState::LocalStopped)?;
            } else {
                let _ = self.stop_local_locked(backend, id);
            }
            return Err(error);
        }
        if cancellation.is_cancelled() {
            self.stop_local_locked(backend, id)?;
            return Err(super::cancelled());
        }
        self.set_state(id, EchoSessionState::Active)
    }

    pub(super) fn local_stopped(&self, id: &str) -> Result<bool, ProviderError> {
        Ok(matches!(
            self.state(id)?,
            Some(EchoSessionState::LocalStopped | EchoSessionState::DeleteAcknowledged)
        ))
    }

    fn state(&self, id: &str) -> Result<Option<EchoSessionState>, ProviderError> {
        Ok(self
            .lifecycle
            .lock()
            .map_err(|_| super::invalid_response())?
            .sessions
            .get(id)
            .copied())
    }

    pub(super) fn record_local_absent(&self, id: &str) -> Result<(), ProviderError> {
        if self.state(id)? == Some(EchoSessionState::Allocated) {
            self.set_state(id, EchoSessionState::LocalStopped)?;
        }
        Ok(())
    }

    pub(super) fn delete_acknowledged(&self, id: &str) -> Result<bool, ProviderError> {
        Ok(self.state(id)? == Some(EchoSessionState::DeleteAcknowledged))
    }

    pub(super) fn record_delete_acknowledged(&self, id: &str) -> Result<(), ProviderError> {
        self.set_state(id, EchoSessionState::DeleteAcknowledged)
    }

    pub(super) fn pending_ids(&self) -> Result<Vec<String>, ProviderError> {
        Ok(self
            .lifecycle
            .lock()
            .map_err(|_| super::unavailable())?
            .sessions
            .iter()
            .filter(|(_, state)| {
                matches!(
                    state,
                    EchoSessionState::StopPending | EchoSessionState::LocalStopped
                )
            })
            .map(|(id, _)| id.clone())
            .collect())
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

    #[cfg(test)]
    pub(crate) fn insert(&self, id: &str) -> Result<(), ProviderError> {
        self.reserve_allocation(id)?;
        self.set_state(id, EchoSessionState::Active)
    }

    #[cfg(test)]
    pub(crate) fn close_session(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
    ) -> Result<(), ProviderError> {
        let lock = self.session_stop_lock(id)?;
        let _guard = lock.lock().map_err(|_| super::invalid_response())?;
        self.stop_local_locked(backend, id)?;
        self.remove(id)
    }

    // Only the canonical per-session fence may change local sender ownership.
    pub(super) fn stop_local_locked(
        &self,
        backend: &dyn DidEchoBackend,
        id: &str,
    ) -> Result<(), ProviderError> {
        match self.state(id)? {
            None | Some(EchoSessionState::LocalStopped | EchoSessionState::DeleteAcknowledged) => {
                return Ok(());
            }
            Some(EchoSessionState::Allocated) => {
                return self.set_state(id, EchoSessionState::LocalStopped);
            }
            Some(EchoSessionState::Active | EchoSessionState::StopPending) => {}
        }
        // Withdraw egress before any blocking STOP. Keep the identity on error.
        self.set_state(id, EchoSessionState::StopPending)?;
        backend.stop(id)?;
        backend.forget(id)?;
        self.set_state(id, EchoSessionState::LocalStopped)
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
        Ok(self.state(id)? == Some(EchoSessionState::Active))
    }

    #[cfg(test)]
    pub(crate) fn remove(&self, id: &str) -> Result<(), ProviderError> {
        self.lifecycle
            .lock()
            .map_err(|_| super::invalid_response())?
            .sessions
            .remove(id);
        Ok(())
    }
}
