//! Bounded reconciliation of uncertain RT1 worker STOP results.
//! This is part of the canonical owner-lab HTTP state, never a second runtime.
use std::sync::Arc;

use super::{AppState, Rt1HttpState, Rt1RemoteMediaRevocation};

const MAX_TRACKED_REMOTE_OPERATIONS: usize = 64;
const MAX_CONCURRENT_REMOTE_STOPS: usize = 4;

impl Rt1HttpState {
    pub(super) fn register_remote(
        &self,
        retry_id: String,
        remote: Arc<Rt1RemoteMediaRevocation>,
    ) -> Result<(), String> {
        let mut pending = self.remote_cleanup.lock();
        if pending.len() >= MAX_TRACKED_REMOTE_OPERATIONS || pending.contains_key(&retry_id) {
            return Err("RT1_REMOTE_CLEANUP_CAPACITY_EXCEEDED".into());
        }
        // The callback only signals this already-running reconciler; it
        // never starts a second STOP worker or makes a network request.
        let wake = Arc::clone(&self.cleanup_notify);
        remote.install_revoke_notifier(move || {
            let (sequence, ready) = &*wake;
            let mut number = sequence.lock();
            *number = number.wrapping_add(1);
            drop(number);
            ready.notify_one();
        });
        pending.insert(retry_id, remote);
        Ok(())
    }

    pub(super) fn reconcile_remote_stops(&self) {
        // Only revoked operations are eligible. Never stop an active
        // visitor merely because its handle is present in this registry.
        let pending: Vec<_> = self
            .remote_cleanup
            .lock()
            .iter()
            .filter(|(_, remote)| remote.is_revoked())
            .map(|(id, remote)| (id.clone(), Arc::clone(remote)))
            .collect();
        // Fence every expired visitor before any potentially slow remote STOP.
        // Reuse the canonical undelivered-response revoke path: it cancels
        // local provider permits and TCP delivery without claiming STOP.
        for (id, _) in &pending {
            let conversation = self.conversations.lock().get(id).cloned();
            if let Some(conversation) = conversation {
                conversation.revoke_undelivered_start();
            }
        }
        // Bounded parallelism within the existing reconciler. Each operation
        // retains its canonical STOP gate and no registry lock spans I/O.
        for batch in pending.chunks(MAX_CONCURRENT_REMOTE_STOPS) {
            std::thread::scope(|scope| {
                for (id, remote) in batch {
                    if std::thread::Builder::new()
                        .spawn_scoped(scope, move || self.reconcile_one_remote_stop(id, remote))
                        .is_err()
                    {
                        // Keep the entry for the next pass if a thread cannot start.
                        eprintln!("RT1 remote STOP worker unavailable; retry retained");
                    }
                }
            });
        }
    }

    fn reconcile_one_remote_stop(&self, id: &str, remote: &Arc<Rt1RemoteMediaRevocation>) {
        if remote.is_stop_confirmed() || remote.revoke_confirmed().is_ok() {
            // Confirmed STOP permits local accounting cleanup; unknown
            // outcomes keep the existing retry handle and budget reserve.
            let conversation = self.conversations.lock().get(id).cloned();
            if let Some(conversation) = conversation {
                let stop = conversation.close();
                if stop.is_ok() && conversation.remote_media_stop_confirmed() {
                    // Publish the terminal receipt BEFORE removing the live
                    // registration so a racing browser status/close can retry.
                    self.remember_completed_stop(id);
                }
                if super::finalize_registered_stop(
                    &self.conversations,
                    id,
                    &conversation,
                    stop,
                    conversation.has_remote_video_stop_receipt_path(),
                )
                .is_err()
                {
                    return;
                }
            }
            let mut registry = self.remote_cleanup.lock();
            if registry
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, remote))
            {
                registry.remove(id);
            }
        }
    }
}

/// A single bounded cleanup worker for the lifetime of the local owner lab.
/// Unknown STOP outcomes retain their retry handles and cannot claim success.
pub(crate) fn spawn_cleanup_reconciler(state: &Arc<AppState>) -> std::io::Result<()> {
    let wake = Arc::clone(&state.rt1.cleanup_notify);
    let state = Arc::downgrade(state);
    let budget_state = state.clone();
    std::thread::Builder::new()
        .name("vpr-rt1-stop-reconciler".into())
        .spawn(move || {
            loop {
                // Capture the generation before reconciling so a concurrent revoke
                // cannot be lost between the STOP attempt and the bounded wait.
                let (sequence, ready) = &*wake;
                let before = *sequence.lock();
                let Some(state) = state.upgrade() else {
                    break;
                };
                state.rt1.reconcile_remote_stops();
                drop(state);
                let mut observed = sequence.lock();
                if *observed == before {
                    ready.wait_for(&mut observed, std::time::Duration::from_secs(2));
                }
            }
        })?;
    // Management API reads are independent of STOP and must not delay it.
    super::super::rt1_startup::spawn_budget_reconciler(budget_state)?;
    // No HTTP listener may serve RT1 if its only STOP retry worker failed
    // to start. The caller propagates this error during startup.
    Ok(())
}

pub(super) fn completed_stop_response() -> super::HttpResponse {
    super::json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "active": false,
            "local_stop_confirmed": true,
            "remote_stop_confirmed": true,
            "remote_video_stop_confirmed": true,
        }),
    )
}
