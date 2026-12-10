use std::sync::{Arc, atomic::Ordering};
use std::thread;
use std::time::{Duration, Instant};

use vpr_domain::Rt0ReasonCode;
use vpr_owner_lab::LabError;

use super::{AppState, HttpResponse, error_response, json_response, lab_error_response};

pub(super) fn reject_if_session_ending(state: &AppState) -> Result<(), HttpResponse> {
    if state.session_end_requested.load(Ordering::Acquire) {
        Err(error_response(409, "INVALID_STATE_TRANSITION"))
    } else {
        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionEndBody {
    // Legacy internal callers may still send {}. Browsers must include their
    // observed session sequence to prevent stale tabs closing a newer session.
    #[serde(default)]
    expected_session_sequence: Option<u64>,
}

pub(super) fn end_session_response(
    request: &mut tiny_http::Request,
    state: &Arc<AppState>,
    close: bool,
) -> Result<HttpResponse, HttpResponse> {
    let body: SessionEndBody = super::parse_json(request)?;
    end_session(state, close, body.expected_session_sequence)
}

fn request_voice_cancel(state: &AppState) {
    if !state.voice_busy.load(Ordering::Acquire) {
        return;
    }
    state.voice_cancel_requested.store(true, Ordering::Release);
    if let Some(handle) = state.active_voice_interrupt.lock().clone() {
        let _ = handle.interrupt();
    }
    let _ = super::http_voice::cancel_active_input(
        state,
        LabError::Runtime(Rt0ReasonCode::TurnCancelled),
    );
}

/// Registers the just-created session only if no concurrent revoke already won.
/// The registration and end-session fence use the same small mutex, never the
/// worker-owned engine mutex. A start racing revoke fails closed.
pub(super) fn register_started_session(
    state: &AppState,
    engine: &mut vpr_owner_lab::OwnerLabEngine,
) -> Result<(), LabError> {
    let mut registered = state.session_revocation.lock();
    if state.session_end_requested.load(Ordering::Acquire) {
        // The start may have been executing against the provider when the
        // user revoked. Do not return an active transport/token to that caller.
        drop(registered);
        let _ = engine.revoke();
        state.session_end_requested.store(false, Ordering::Release);
        return Err(LabError::InvalidState);
    }
    *registered = Some(
        engine
            .session_revocation_handle()
            .ok_or(LabError::InvalidState)?,
    );
    *state.backend_stop.lock() = engine.backend_stop_handle();
    Ok(())
}

/// Fences the exact session generation before audio/provider work. This
/// invalidates the *shared Rust authorization epoch* without waiting for the
/// engine mutex held by a slow STT/LLM worker. Diagnostics may still be flushed
/// before the final close, but no new canonical provider permits can be issued.
fn fence_authority(
    state: &AppState,
    expected_session_sequence: Option<u64>,
) -> Result<bool, HttpResponse> {
    // Start holds replay_source through the new-session registration. This
    // ordering ensures an old tab cannot fence a newer generation.
    let (revoker, backend_stop) = {
        let mut replay = state.replay_source.lock();
        let registered = state.session_revocation.lock();
        let current = state.active_session_sequence.load(Ordering::Acquire);
        if current == 0 || expected_session_sequence.is_some_and(|id| id == 0 || id != current) {
            return Err(error_response(409, "INVALID_STATE_TRANSITION"));
        }
        let Some(revoker) = registered.clone() else {
            return Err(error_response(409, "INVALID_STATE_TRANSITION"));
        };
        state.session_end_requested.store(true, Ordering::Release);
        *replay = None;
        (revoker, state.backend_stop.lock().clone())
    };
    // Canonical revoke is FIRST. If the engine is idle, let its normal
    // cleanup path issue the single provider STOP. Only use the independent
    // stop-only capability when a stalled worker still owns the engine mutex;
    // dispatching both paths duplicates STOP against non-idempotent providers.
    revoker
        .revoke_authority()
        .map_err(|code| lab_error_response(&LabError::Runtime(code)))?;
    request_voice_cancel(state);
    let stopped = match state.engine.try_lock() {
        Ok(mut engine) => {
            engine
                .revoke()
                .map_err(|error| lab_error_response(&error))?;
            true
        }
        Err(std::sync::TryLockError::WouldBlock) => {
            backend_stop.is_none_or(|handle| handle.stop().is_ok())
        }
        Err(std::sync::TryLockError::Poisoned(_)) => {
            return Err(error_response(500, "INTERNAL_ERROR"));
        }
    };
    // STOP is not a provider-drain receipt. Never acknowledge a fence while
    // an admitted STT/LLM/TTS request is still in flight.
    Ok(stopped && revoker.await_provider_quiescence(Duration::ZERO))
}

/// First phase of user Close: deny new turns and revoke provider authority now.
/// Unlike Close, this intentionally leaves the bounded evidence recorder open.
pub(super) fn fence_session_response(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<HttpResponse, HttpResponse> {
    let body: SessionEndBody = super::parse_json(request)?;
    // Unlike legacy revoke/close, the new pre-flush fence is always strictly
    // generation-bound. An unscoped stale tab must not fence another session.
    let sequence = body
        .expected_session_sequence
        .filter(|sequence| *sequence > 0)
        .ok_or_else(|| error_response(400, "INVALID_INPUT"))?;
    if !fence_authority(state, Some(sequence))? {
        return Err(error_response(502, "PROVIDER_STOP_UNCONFIRMED"));
    }
    Ok(json_response(200, &serde_json::json!({"ok": true})))
}

// The HTTP request must never wait indefinitely for a vendor STT/LLM socket.
// A timed-out worker is already fenced from new canonical egress. Carry its
// local provider teardown to completion once the *same generation* quiesces.
// The bounded worker cannot close a later session; no fake "closed" status is
// published while the old provider resource has not actually been released.
fn complete_deferred_session(
    state: &AppState,
    close: bool,
    expected_generation: u64,
) -> Result<(), HttpResponse> {
    if expected_generation == 0
        || state.active_session_sequence.load(Ordering::Acquire) != expected_generation
        || !state.session_end_requested.load(Ordering::Acquire)
    {
        return Err(error_response(409, "INVALID_STATE_TRANSITION"));
    }
    let mut engine = state
        .engine
        .lock()
        .map_err(|_| error_response(500, "INTERNAL_ERROR"))?;
    if state.active_session_sequence.load(Ordering::Acquire) != expected_generation {
        return Err(error_response(409, "INVALID_STATE_TRANSITION"));
    }
    if close && !super::http_h3_clip::gpu_stop_confirmed(state, expected_generation) {
        return Err(error_response(502, "H3_GPU_STOP_UNCONFIRMED"));
    }
    if close {
        engine.close()
    } else {
        engine.revoke()
    }
    .map_err(|error| lab_error_response(&error))?;

    *state.replay_source.lock() = None;
    *state.backend_stop.lock() = None;
    state.evidence.lock().seal_session();
    if close {
        *state.active_voice_interrupt.lock() = None;
        state.voice_cancel_requested.store(false, Ordering::Release);
        state.voice_busy.store(false, Ordering::Release);
        *state.session_revocation.lock() = None;
        *state.h3_session_hold.lock() = None;
        state.active_session_sequence.store(0, Ordering::Release);
        state.session_end_requested.store(false, Ordering::Release);
    }
    Ok(())
}

fn provider_egress_quiescent(state: &AppState, timeout: Duration) -> bool {
    // Clone canonical session authority and release the registry lock before
    // waiting. Never hold the registry or engine mutex during provider I/O.
    let revoker = state.session_revocation.lock().clone();
    revoker.is_none_or(|revoker| revoker.await_provider_quiescence(timeout))
}

fn finish_after_quiescence(state: &AppState, close: bool, expected_generation: u64) {
    // A single request can time out after the canonical authority has already
    // been revoked. Finish only when the voice worker has released its output
    // stream. Do not evict a live stream or claim provider cleanup succeeded.
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        if state.active_session_sequence.load(Ordering::Acquire) != expected_generation
            || !state.session_end_requested.load(Ordering::Acquire)
        {
            return;
        }
        if state.voice_streams.wait_until_quiescent()
            && provider_egress_quiescent(state, Duration::from_millis(100))
        {
            if complete_deferred_session(state, close, expected_generation).is_ok() {
                return;
            }
            // Keep the generation fenced and retry bounded cleanup instead
            // of silently abandoning it on a transient provider failure.
            eprintln!("session cleanup unconfirmed; retrying fenced generation");
            thread::sleep(Duration::from_millis(250));
        }
    }
    // Remain fenced and visibly unfinished. A later explicit Close can retry;
    // automatic success would be false if a provider refuses to quiesce.
}

fn end_session(
    state: &Arc<AppState>,
    close: bool,
    expected_session_sequence: Option<u64>,
) -> Result<HttpResponse, HttpResponse> {
    let _stopped = fence_authority(state, expected_session_sequence)?;
    let expected_generation = state.active_session_sequence.load(Ordering::Acquire);
    if !state.voice_streams.wait_until_quiescent()
        || !provider_egress_quiescent(state, Duration::ZERO)
    {
        let worker_state = Arc::clone(state);
        thread::spawn(move || {
            finish_after_quiescence(&worker_state, close, expected_generation);
        });
        return Err(error_response(504, "PROVIDER_TIMEOUT"));
    }
    complete_deferred_session(state, close, expected_generation)?;
    Ok(json_response(200, &serde_json::json!({"ok": true})))
}
