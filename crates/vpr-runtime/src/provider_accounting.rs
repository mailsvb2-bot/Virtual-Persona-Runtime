//! Accounting capability supplied by the canonical owner before session activation.
use std::fmt::Debug;
use vpr_integration::{ProviderDescriptor, UsageEvidence};
use crate::RuntimeDenyReason;

/// A durable reservation for exactly one provider operation. Dropping it must
/// NOT release funds: the provider outcome may be unknown.
pub trait ProviderReservation: Debug + Send + Sync {
    /// Record only authenticated final charges, never estimated usage.
    ///
    /// # Errors
    /// Rejects inconsistent or unpersistable receipts.
    fn settle(&self, evidence: &UsageEvidence) -> Result<(), RuntimeDenyReason>;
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
