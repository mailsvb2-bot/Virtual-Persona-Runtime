//! Accounting capability binding for the existing `OwnerLabEngine` and `ActiveSession`.
use std::sync::Arc;

use vpr_domain::RealtimeSessionState;
use vpr_runtime::{ActiveSession, ProviderAccounting};

use super::{LabError, OwnerLabEngine};

impl OwnerLabEngine {
    /// Install the canonical accounting capability before session startup.
    ///
    /// # Errors
    /// Rejects replacement or mutation of a live session.
    pub fn bind_provider_accounting(
        &mut self,
        accounting: Arc<dyn ProviderAccounting>,
    ) -> Result<(), LabError> {
        if self.provider_accounting.is_some()
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.state() != RealtimeSessionState::Closed)
        {
            return Err(LabError::InvalidState);
        }
        self.provider_accounting = Some(accounting);
        Ok(())
    }

    pub(crate) fn has_provider_accounting(&self) -> bool {
        self.provider_accounting.is_some()
    }

    pub(super) fn bind_session_accounting(
        &self,
        session: &mut ActiveSession,
    ) -> Result<(), LabError> {
        if let Some(accounting) = &self.provider_accounting {
            session
                .bind_provider_accounting(Arc::clone(accounting))
                .map_err(LabError::Runtime)?;
        }
        Ok(())
    }
}
