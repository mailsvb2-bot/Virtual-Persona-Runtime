//! Accounting capability supplied by the canonical owner before session activation.
use crate::RuntimeDenyReason;
use std::fmt::Debug;
use vpr_integration::{ProviderDescriptor, UsageEvidence};

/// A durable reservation for exactly one provider operation. Dropping it must
/// NOT release funds: the provider outcome may be unknown.
pub trait ProviderReservation: Debug + Send + Sync {
    fn dispatch_limit(&self) -> Option<vpr_integration::FinancialDispatchLimit> {
        None
    }

    /// Correlation identity for the exact durable financial reservation.
    /// This is not a provider receipt or an authorization credential.
    fn operation_id(&self) -> Option<&str> {
        None
    }

    /// Bind an allocated remote avatar to the existing durable reservation.
    /// Implementations without a durable identity owner must deny.
    /// # Errors
    /// Denies unsupported or conflicting identity persistence.
    fn bind_avatar_session(&self, _session_id: &str) -> Result<(), RuntimeDenyReason> {
        Err(RuntimeDenyReason::EgressDenied)
    }

    /// Check whether the original durable reservation was already settled.
    /// # Errors
    /// Reports an unavailable or inconsistent canonical ledger.
    fn confirmed_charge(&self) -> Result<Option<u64>, RuntimeDenyReason> {
        Ok(None)
    }

    /// Persist provider-confirmed remote media closure before final avatar billing.
    /// # Errors
    /// Denies unsupported or unavailable durable recording.
    fn confirm_avatar_stop(&self) -> Result<(), RuntimeDenyReason> {
        Err(RuntimeDenyReason::EgressDenied)
    }

    /// Release a reservation proven never to have entered provider I/O.
    /// # Errors
    /// Unsupported ledgers retain the hold.
    fn cancel_before_dispatch(&self) -> Result<(), RuntimeDenyReason> {
        Err(RuntimeDenyReason::EgressDenied)
    }

    /// Record only authenticated final charges, never estimated usage.
    ///
    /// # Errors
    /// Rejects inconsistent or unpersistable receipts.
    fn settle(&self, evidence: &UsageEvidence) -> Result<(), RuntimeDenyReason>;

    /// Revalidate current authority for an operation covered by this reservation.
    /// No new reservation is created. Unsupported implementations deny.
    ///
    /// # Errors
    /// Denies stale authority or a reservation that cannot be reused.
    fn authorize_continuation(&self) -> Result<(), RuntimeDenyReason> {
        Err(RuntimeDenyReason::EgressDenied)
    }
}

/// Existing owner ledger adapter; runtime does not own another balance.
pub trait ProviderAccounting: Debug + Send + Sync {
    /// Durably reserve a verified upper bound before provider I/O.
    ///
    /// # Errors
    /// Rejects unknown pricing, missing rights or insufficient funds.
    fn reserve(
        &self,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
    ) -> Result<Box<dyn ProviderReservation>, RuntimeDenyReason>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderOperation {
    Llm,
    Stt,
    Tts,
    Avatar,
}
