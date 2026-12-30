//! Per-credential reservation of the existing memory egress registry.
//! The mutex protects only identity/ownership, never database or provider I/O.
use super::{HttpResponse, error_response};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use vpr_rt1_text_memory_postgres::egress::{MemoryEgressFence, StopResult};

type Key = [u8; 32];

#[derive(Default)]
struct Entry {
    fence: Weak<MemoryEgressFence>,
    owner: Option<Arc<()>>,
    quarantined: bool,
}

#[derive(Default)]
struct Registry {
    entries: Mutex<HashMap<Key, Entry>>,
}

static EGRESS_REGISTRY: OnceLock<Registry> = OnceLock::new();

pub(crate) struct MemoryAdmission<'a> {
    registry: &'a Registry,
    key: Key,
    owner: Arc<()>,
    privacy: bool,
}

fn unavailable() -> HttpResponse {
    error_response(503, "RT1_MEMORY_FENCE_UNAVAILABLE")
}

pub(super) fn acquire(
    token: &str,
    privacy: bool,
) -> Result<MemoryAdmission<'static>, HttpResponse> {
    EGRESS_REGISTRY
        .get_or_init(Registry::default)
        .acquire(token, privacy)
}

impl Registry {
    fn acquire(&self, token: &str, privacy: bool) -> Result<MemoryAdmission<'_>, HttpResponse> {
        let key = Sha256::digest(token.as_bytes()).into();
        let mut entries = self.entries.lock().map_err(|_| unavailable())?;
        entries.retain(|_, entry| {
            entry.owner.is_some() || entry.quarantined || entry.fence.strong_count() > 0
        });
        if !entries.contains_key(&key) && entries.len() >= 512 {
            return Err(error_response(503, "RT1_MEMORY_FENCE_CAPACITY"));
        }
        let entry = entries.entry(key).or_default();
        if entry.owner.is_some() {
            return Err(error_response(409, "RT1_MEMORY_OPERATION_PENDING"));
        }
        if entry.quarantined && !privacy {
            return Err(error_response(409, "RT1_MEMORY_PRIVACY_UNCONFIRMED"));
        }
        let owner = Arc::new(());
        entry.owner = Some(Arc::clone(&owner));
        Ok(MemoryAdmission {
            registry: self,
            key,
            owner,
            privacy,
        })
    }
}

impl MemoryAdmission<'_> {
    pub(super) fn is_privacy(&self) -> bool {
        self.privacy
    }

    fn with_entry<T>(
        &self,
        f: impl FnOnce(&mut Entry) -> Result<T, HttpResponse>,
    ) -> Result<T, HttpResponse> {
        let mut entries = self.registry.entries.lock().map_err(|_| unavailable())?;
        let entry = entries.get_mut(&self.key).ok_or_else(unavailable)?;
        if !entry
            .owner
            .as_ref()
            .is_some_and(|owner| Arc::ptr_eq(owner, &self.owner))
        {
            return Err(unavailable());
        }
        f(entry)
    }

    pub(super) fn matches(&self, token: &str) -> bool {
        let key: Key = Sha256::digest(token.as_bytes()).into();
        self.key == key
    }

    pub(super) fn fence(&self, token: &str) -> Result<Arc<MemoryEgressFence>, HttpResponse> {
        if !self.matches(token) {
            return Err(unavailable());
        }
        self.with_entry(|entry| {
            if self.privacy || entry.quarantined {
                return Err(error_response(409, "RT1_MEMORY_PRIVACY_UNCONFIRMED"));
            }
            if let Some(existing) = entry.fence.upgrade() {
                // Unexpected revocation/poison is never permission to mint
                // another generation. Only a verified transition clears it.
                if existing.is_revoked() {
                    return Err(unavailable());
                }
                return Ok(existing);
            }
            let created = Arc::new(MemoryEgressFence::new());
            entry.fence = Arc::downgrade(&created);
            Ok(created)
        })
    }

    pub(super) fn seal_and_drain(&self, timeout: Duration) -> Result<bool, HttpResponse> {
        let old = self.with_entry(|entry| {
            if !self.privacy {
                return Err(unavailable());
            }
            entry.quarantined = true;
            Ok(entry.fence.upgrade())
        })?;
        // The reservation remains held while draining, but no registry
        // mutex spans the wait. Same-key acquisition cannot reopen admission.
        Ok(old.is_none_or(|fence| fence.revoke(timeout) == StopResult::Drained))
    }

    pub(super) fn complete_privacy(&self) -> Result<(), HttpResponse> {
        self.with_entry(|entry| {
            if !self.privacy || !entry.quarantined {
                return Err(unavailable());
            }
            // Existing ports keep their revoked Arc. New authenticated
            // admissions after an independently verified transition get a
            // fresh generation, not a reopened generation.
            entry.fence = Weak::new();
            entry.quarantined = false;
            Ok(())
        })
    }
}

impl Drop for MemoryAdmission<'_> {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.registry.entries.lock()
            && let Some(entry) = entries.get_mut(&self.key)
            && entry
                .owner
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(owner, &self.owner))
        {
            entry.owner = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    fn ok<T>(result: Result<T, HttpResponse>) -> T {
        result.map_err(|response| response.status_code().0).unwrap()
    }

    #[test]
    fn in_flight_revoke_cannot_mint_new_fence_or_reopen_without_verified_transition() {
        let registry = Registry::default();
        let first = ok(registry.acquire("token", false));
        let old = ok(first.fence("token"));
        let lease = old.admit_owned(1).unwrap();
        drop(first);

        let privacy = ok(registry.acquire("token", true));
        assert!(!ok(privacy.seal_and_drain(Duration::ZERO)));
        assert!(registry.acquire("token", false).is_err());
        assert!(registry.acquire("token", true).is_err());
        assert!(registry.acquire("other", false).is_ok());
        assert!(old.admit_owned(1).is_none());
        drop(privacy);
        assert!(registry.acquire("token", false).is_err());

        drop(lease);
        let retry = ok(registry.acquire("token", true));
        assert!(ok(retry.seal_and_drain(Duration::ZERO)));
        ok(retry.complete_privacy());
        drop(retry);
        let new = ok(ok(registry.acquire("token", false)).fence("token"));
        assert!(!Arc::ptr_eq(&old, &new));
        assert!(old.admit_owned(1).is_none());
        assert!(new.admit_owned(2).is_some());
    }

    #[test]
    fn binding_reservation_prevents_privacy_admission_until_registration_boundary() {
        let registry = Registry::default();
        let reservation = ok(registry.acquire("token", false));
        let old = ok(reservation.fence("token"));
        assert!(registry.acquire("token", true).is_err());
        assert!(!old.is_revoked());
        assert!(registry.acquire("token", false).is_err());
        drop(reservation);
        let privacy = ok(registry.acquire("token", true));
        assert!(ok(privacy.seal_and_drain(Duration::ZERO)));
        assert!(old.is_revoked());
    }

    #[test]
    fn registry_poison_fails_closed_for_acquire_and_stop() {
        let registry = Registry::default();
        let privacy = ok(registry.acquire("token", true));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = registry.entries.lock().unwrap();
            panic!("test poison");
        }));
        assert!(privacy.seal_and_drain(Duration::ZERO).is_err());
        assert!(privacy.complete_privacy().is_err());
        assert!(registry.acquire("token", false).is_err());
        assert!(registry.acquire("other", true).is_err());
    }
    #[test]
    fn exact_marker_does_not_authorize_another_token_or_unexpected_revocation() {
        let registry = Registry::default();
        let initial = ok(registry.acquire("token", false));
        assert!(initial.fence("foreign").is_err());
        let old = ok(initial.fence("token"));
        assert_eq!(old.revoke(Duration::ZERO), StopResult::Drained);
        drop(initial);
        let reservation = ok(registry.acquire("token", false));
        assert!(reservation.fence("token").is_err());
    }

    #[test]
    fn bounded_registry_never_evicts_live_reservation_or_quarantine() {
        let registry = Registry::default();
        let reservations: Vec<_> = (0..512)
            .map(|id| ok(registry.acquire(&id.to_string(), false)))
            .collect();
        assert_eq!(
            registry
                .acquire("extra", false)
                .err()
                .unwrap()
                .status_code()
                .0,
            503
        );
        drop(reservations);
        let privacy = ok(registry.acquire("token", true));
        assert!(ok(privacy.seal_and_drain(Duration::ZERO)));
        drop(privacy);
        assert!(registry.acquire("token", false).is_err());
        for i in 0..511 {
            let privacy = ok(registry.acquire(&format!("quarantine-{i}"), true));
            assert!(ok(privacy.seal_and_drain(Duration::ZERO)));
        }
        assert_eq!(
            registry
                .acquire("extra", false)
                .err()
                .unwrap()
                .status_code()
                .0,
            503
        );
        let retry = ok(registry.acquire("token", true));
        assert!(ok(retry.seal_and_drain(Duration::ZERO)));
        ok(retry.complete_privacy());
        drop(retry);
        assert!(registry.acquire("extra", false).is_ok());
    }
}
