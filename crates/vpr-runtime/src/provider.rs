use vpr_integration::{CancellationProbe, ProviderError, ProviderErrorKind};
use vpr_policy::{AuthorityScope, DataClass};

use crate::cancellation::ProviderCancellation;
use crate::error::{ProviderExecutionError, RuntimeDenyReason};
use crate::execution_gate::ProviderEgressGuard;
pub(crate) use crate::provider_accounting::ProviderOperation;
use crate::provider_accounting::ProviderReservation;

/// Internal linearized capability for one immediate provider operation.
///
/// It is never exposed to callers; public provider execution methods acquire and consume it
/// inside one runtime call, eliminating delayed or repeated permit use.
#[derive(Debug)]
pub(crate) struct ProviderExecutionPermit {
    pub(crate) cancellation: ProviderCancellation,
    // Owns the lifetime of one canonical provider dispatch, including streams.
    // Drop means local I/O returned; it is not a remote audio/video STOP receipt.
    #[allow(dead_code)] // Held for its Drop side effect, never read as a value.
    pub(crate) active_egress: Option<ProviderEgressGuard>,
    pub(crate) reservation: Option<Box<dyn ProviderReservation>>,
    pub(crate) dispatched: std::sync::atomic::AtomicBool,
}

impl Drop for ProviderExecutionPermit {
    fn drop(&mut self) {
        // Only this linear permit knows whether provider I/O was admitted.
        // A crash or uncertain dispatch retains the original durable hold.
        if !self.dispatched.load(std::sync::atomic::Ordering::Acquire)
            && let Some(reservation) = &self.reservation
            && reservation.cancel_before_dispatch().is_err()
        {
            eprintln!("VPR undispatched reservation cancellation failed; hold retained");
        }
    }
}

impl ProviderExecutionPermit {
    /// Revalidate the canonical reservation immediately before provider I/O.
    /// CREATE uses this separately to preserve late allocation identity for STOP.
    pub(crate) fn authorize_dispatch(&self) -> Result<(), ProviderExecutionError> {
        if self.cancellation.is_cancelled() {
            return Err(RuntimeDenyReason::TurnCancelled.into());
        }
        if let Some(reservation) = &self.reservation {
            reservation.authorize_continuation()?;
        }
        // The durable authority check may overlap cancellation.
        if self.cancellation.is_cancelled() {
            return Err(RuntimeDenyReason::TurnCancelled.into());
        }
        // A stream retains the same permit for subsequent chunk reads.
        self.dispatched
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub(crate) fn settle(
        &self,
        usage: &vpr_integration::UsageEvidence,
    ) -> Result<(), ProviderExecutionError> {
        if let Some(reservation) = &self.reservation {
            reservation.settle(usage)?;
        }
        Ok(())
    }

    /// Persist authenticated usage even if authority is revoked during I/O.
    /// Cancellation still wins over output delivery; unknown usage stays held.
    pub(crate) fn dispatch_accounted<T>(
        &self,
        operation: impl FnOnce(&dyn CancellationProbe) -> Result<T, ProviderError>,
        usage: impl FnOnce(&T) -> &vpr_integration::UsageEvidence,
    ) -> Result<T, ProviderExecutionError> {
        let mut settlement = Ok(());
        let result = self.dispatch(|cancellation| {
            let value = operation(cancellation)?;
            settlement = self.settle(usage(&value));
            Ok(value)
        });
        let value = result?;
        settlement?;
        Ok(value)
    }

    /// Check the same canonical cancellation before and after provider I/O.
    /// Even a misbehaving provider's late success is never authorized output.
    pub(crate) fn dispatch<T>(
        &self,
        operation: impl FnOnce(&dyn CancellationProbe) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderExecutionError> {
        self.authorize_dispatch()?;
        let result = operation(&self.cancellation);
        if self.cancellation.is_cancelled() {
            return match result {
                Err(error) if error.kind == ProviderErrorKind::Cancelled => {
                    Err(ProviderExecutionError::Provider(error))
                }
                _ => Err(ProviderExecutionError::Denied(
                    RuntimeDenyReason::TurnCancelled,
                )),
            };
        }
        result.map_err(ProviderExecutionError::from)
    }
}

impl ProviderOperation {
    /// RT0 fail-closed rule: until payload provenance can prove a lower class,
    /// every unstructured external-provider payload is treated as biometric.
    #[must_use]
    pub(crate) const fn data_class(self) -> DataClass {
        match self {
            Self::Llm | Self::Stt | Self::Tts | Self::Avatar => DataClass::Biometric,
        }
    }

    #[must_use]
    pub(crate) fn required_scope(self) -> AuthorityScope {
        let scope = match self {
            Self::Llm | Self::Stt | Self::Tts | Self::Avatar => "provider.egress",
        };
        AuthorityScope::new(scope).expect("canonical provider scope is non-empty")
    }
}

// One provider admission path for session-bound and scoped accounting.
impl crate::ActiveTurn {
    /// Bind one immutable accounting capability before any provider operation.
    /// # Errors
    /// Rejects overlapping session or turn accounting authorities.
    pub fn with_turn_accounting(
        mut self,
        accounting: std::sync::Arc<dyn crate::ProviderAccounting>,
    ) -> Result<Self, RuntimeDenyReason> {
        if self.turn_accounting.is_some() || self.gate.has_accounting() {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        self.turn_accounting = Some(accounting);
        Ok(self)
    }

    pub(crate) fn issue_provider_operation_with_accounting(
        &self,
        operation: ProviderOperation,
        provider: &vpr_integration::ProviderDescriptor,
    ) -> Result<ProviderExecutionPermit, RuntimeDenyReason> {
        let scoped = self.turn_accounting.as_deref();
        if scoped.is_some() && self.gate.has_accounting() {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        let required_scope = operation.required_scope();
        let mut permit = self.issue_provider_permit(&required_scope, operation.data_class())?;
        if permit.cancellation.is_cancelled() {
            return Err(RuntimeDenyReason::TurnCancelled);
        }
        permit.reservation = if let Some(accounting) = scoped {
            Some(accounting.reserve(operation, provider)?)
        } else {
            self.gate.reserve_provider(operation, provider)?
        };
        permit.cancellation.bind_accounting_operation(
            permit
                .reservation
                .as_ref()
                .and_then(|reservation| reservation.operation_id()),
        );
        permit.cancellation.bind_financial_limit(
            permit
                .reservation
                .as_ref()
                .and_then(|reservation| reservation.dispatch_limit()),
        );
        // Durable reservation can overlap revocation. Do not dispatch a
        // cancelled permit even when the owner transaction succeeded.
        if permit.cancellation.is_cancelled() {
            return Err(RuntimeDenyReason::TurnCancelled);
        }
        Ok(permit)
    }
}
