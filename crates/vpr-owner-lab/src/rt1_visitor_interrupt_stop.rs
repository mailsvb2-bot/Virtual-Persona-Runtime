//! Retryable, deduplicated RT1 provider STOP dispatch for a revoked visitor.
//! The owner authority fence runs synchronously before entering this helper.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::LiveVisitorInterrupt;

// Release the existing STOP lease even if the worker unwinds or cannot start.
struct StopLease(Arc<AtomicBool>);

impl Drop for StopLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Dispatch a bounded best-effort STOP without consuming the canonical handle.
/// The explicit close path still requires independently confirmed provider STOP.
pub(super) fn dispatch(interrupt: &LiveVisitorInterrupt) {
    if interrupt.stop_confirmed.load(Ordering::Acquire)
        || interrupt.stop_in_flight.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let stop = interrupt.backend_stop.lock().clone();
    if let Some(stop) = stop {
        let lease = StopLease(Arc::clone(&interrupt.stop_in_flight));
        let confirmed = Arc::clone(&interrupt.stop_confirmed);
        if std::thread::Builder::new()
            .name("vpr-rt1-backend-stop".into())
            .spawn(move || {
                let _lease = lease;
                match stop.stop() {
                    Ok(()) => confirmed.store(true, Ordering::Release),
                    Err(error) => eprintln!("RT1 best-effort backend STOP failed: {error:?}"),
                }
            })
            .is_err()
        {
            eprintln!("RT1 backend STOP worker unavailable; STOP remains unconfirmed");
        }
    } else {
        // A CREATE may still be pending. Missing handle must not poison retries.
        interrupt.stop_in_flight.store(false, Ordering::Release);
    }
}

/// Synchronous interruption competes with asynchronous revoke for the SAME
/// provider STOP capability. An in-progress STOP is not a receipt.
/// No second execution path or provider authority is created here.
pub(super) fn stop_for_interruption(
    interrupt: &LiveVisitorInterrupt,
    stop: &vpr_runtime::RealtimeAvatarStopHandle,
) -> Result<(), ()> {
    if interrupt.stop_in_flight.swap(true, Ordering::AcqRel) {
        return Err(());
    }
    let result = stop.stop().map_err(|_| ());
    // An owner revoke may have arrived while interruption owned this fence.
    // The revoke callback was then correctly unable to dispatch another STOP.
    // On release, replay its pending cleanup through the SAME STOP path.
    // A normal voice interruption is NOT a confirmed remote media shutdown.
    let was_revoked = release_interruption_stop(interrupt);
    if was_revoked { Err(()) } else { result }
}

/// Release interruption ownership and resume a revoke that raced with it.
/// No remote STOP receipt is fabricated from a successful voice interruption.
/// A later revoke will acquire the same gate if it arrives after this check.
fn release_interruption_stop(interrupt: &LiveVisitorInterrupt) -> bool {
    interrupt.stop_in_flight.store(false, Ordering::Release);
    if interrupt.cancelled.load(Ordering::Acquire) {
        dispatch(interrupt);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_lease_releases_on_drop_without_confirming_stop() {
        let interrupt = LiveVisitorInterrupt::default();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        drop(StopLease(Arc::clone(&interrupt.stop_in_flight)));
        assert!(!interrupt.stop_in_flight.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
    }

    #[test]
    fn owner_revoke_during_interruption_replays_stop_after_shared_fence_release() {
        let interrupt = LiveVisitorInterrupt::default();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        // Owner callback marks the canonical authority revoked, but it cannot
        // issue a competing STOP while the interruption owns the fence.
        interrupt.stop();
        assert!(interrupt.cancelled.load(Ordering::Acquire));
        assert!(interrupt.stop_in_flight.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));

        assert!(release_interruption_stop(&interrupt));
        // No handle was installed in this deterministic admission race.
        // It must remain retryable for a late CREATE rather than confirmed.
        assert!(!interrupt.stop_in_flight.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
    }

    #[test]
    fn normal_interruption_never_claims_remote_stop_receipt() {
        let interrupt = LiveVisitorInterrupt::default();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        assert!(!release_interruption_stop(&interrupt));
        assert!(!interrupt.stop_in_flight.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
        assert!(!interrupt.cancelled.load(Ordering::Acquire));
    }
}

/// The engine-backed close/Drop path shares the exact STOP ownership used
/// by asynchronous revoke and synchronous visitor interruption. A preflight
/// atomic load is insufficient: revoke could acquire the lease after it.
/// Local success is NOT a durable remote audio/video STOP receipt.
pub(super) fn stop_engine_serialized(
    interrupt: &LiveVisitorInterrupt,
    engine: &parking_lot::Mutex<crate::state::OwnerLabEngine>,
) -> Result<(), String> {
    if interrupt.stop_in_flight.swap(true, Ordering::AcqRel) {
        return Err("RT1_VISITOR_INTERRUPT_STOP_UNCONFIRMED".into());
    }
    // An earlier explicit close may already have completed this exact engine.
    // The local engine can retain a Closed session without an audience, so
    // calling its visitor STOP again would manufacture an InvalidState failure.
    let result = if interrupt.local_stop_confirmed.load(Ordering::Acquire) {
        Ok(())
    } else {
        let result = super::stop_if_uncontended(engine);
        if result.is_ok() {
            interrupt
                .local_stop_confirmed
                .store(true, Ordering::Release);
        }
        result
    };
    resume_revoked_after_engine_stop(interrupt);
    result
}

/// A privacy request and the existing reconciler may close the same visitor
/// concurrently. Join only the existing STOP lease, never the engine mutex
/// or remote provider. A held lease remains unconfirmed at the deadline.
/// Drop and owner callbacks stay nonblocking.
pub(super) fn stop_engine_join(
    interrupt: &LiveVisitorInterrupt,
    engine: &parking_lot::Mutex<crate::state::OwnerLabEngine>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if interrupt.local_stop_confirmed.load(Ordering::Acquire) {
            return Ok(());
        }
        match stop_engine_serialized(interrupt, engine) {
            Err(error) if error == "RT1_VISITOR_INTERRUPT_STOP_UNCONFIRMED" => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(error);
                }
                std::thread::sleep(left.min(Duration::from_millis(5)));
            }
            result => return result,
        }
    }
}

/// A revoke can lose the STOP lease to close/Drop even when the local engine
/// cleanup succeeds. Local success is not an authenticated remote RTP receipt:
/// replay the pending revoke through the existing canonical callback path.
fn resume_revoked_after_engine_stop(interrupt: &LiveVisitorInterrupt) {
    interrupt.stop_in_flight.store(false, Ordering::Release);
    if interrupt.cancelled.load(Ordering::Acquire) {
        dispatch(interrupt);
    }
}

#[cfg(test)]
mod engine_stop_revoke_race_tests {
    use super::*;

    fn test_engine() -> parking_lot::Mutex<crate::state::OwnerLabEngine> {
        use vpr_provider_local_open_source::{LocalOpenSourceAvatar, LocalOpenSourceAvatarConfig};
        let provider = LocalOpenSourceAvatar::new(LocalOpenSourceAvatarConfig::new(
            "http://127.0.0.1:1",
            "test-only",
        ))
        .unwrap();
        parking_lot::Mutex::new(
            crate::state::OwnerLabEngine::new(Box::new(provider), true).unwrap(),
        )
    }

    #[test]
    fn explicit_close_joins_existing_lease_then_retains_exact_local_completion() {
        let interrupt = LiveVisitorInterrupt::default();
        let engine = test_engine();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        std::thread::scope(|scope| {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let interrupt = &interrupt;
            let engine = &engine;
            let join = scope.spawn(move || {
                entered_tx.send(()).unwrap();
                stop_engine_join(interrupt, engine, Duration::from_secs(1))
            });
            entered_rx.recv().unwrap();
            assert!(!interrupt.local_stop_confirmed.load(Ordering::Acquire));
            interrupt.stop_in_flight.store(false, Ordering::Release);
            assert!(join.join().unwrap().is_ok());
        });
        assert!(interrupt.local_stop_confirmed.load(Ordering::Acquire));
        // A later close shares this exact local result, even if the engine
        // is busy; remote confirmation remains completely independent.
        let _busy = engine.lock();
        assert!(stop_engine_join(&interrupt, &engine, Duration::ZERO).is_ok());
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
    }

    #[test]
    fn explicit_close_timeout_and_busy_engine_never_confirm_local_cleanup() {
        let interrupt = LiveVisitorInterrupt::default();
        let engine = test_engine();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        assert_eq!(
            stop_engine_join(&interrupt, &engine, Duration::from_millis(5)),
            Err("RT1_VISITOR_INTERRUPT_STOP_UNCONFIRMED".into())
        );
        assert!(!interrupt.local_stop_confirmed.load(Ordering::Acquire));
        interrupt.stop_in_flight.store(false, Ordering::Release);
        let busy = engine.lock();
        assert_eq!(
            stop_engine_join(&interrupt, &engine, Duration::ZERO),
            Err("RT1_PROVIDER_EGRESS_NOT_QUIESCENT".into())
        );
        assert!(!interrupt.local_stop_confirmed.load(Ordering::Acquire));
        drop(busy);
        assert!(stop_engine_join(&interrupt, &engine, Duration::ZERO).is_ok());
        assert!(interrupt.local_stop_confirmed.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
    }

    #[test]
    fn revoked_engine_stop_releases_lease_without_fabricating_remote_receipt() {
        let interrupt = LiveVisitorInterrupt::default();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        interrupt.cancelled.store(true, Ordering::Release);
        // Models a successful local engine cleanup with no remote sender
        // handle yet (e.g. CREATE returned an ambiguous/late session ID).
        resume_revoked_after_engine_stop(&interrupt);
        assert!(!interrupt.stop_in_flight.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
        assert!(interrupt.cancelled.load(Ordering::Acquire));
    }

    #[test]
    fn ordinary_engine_close_does_not_initiate_remote_revoke() {
        let interrupt = LiveVisitorInterrupt::default();
        interrupt.stop_in_flight.store(true, Ordering::Release);
        resume_revoked_after_engine_stop(&interrupt);
        assert!(!interrupt.stop_in_flight.load(Ordering::Acquire));
        assert!(!interrupt.stop_confirmed.load(Ordering::Acquire));
        assert!(!interrupt.cancelled.load(Ordering::Acquire));
    }
}
