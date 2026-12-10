//! Integer-denominated budget reservations for the canonical session owner.
//! Persist the ledger atomically before provider egress. Never infer charges.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    maximum: u64,
    confirmed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt_ref: Option<String>,
    #[serde(default)]
    cancelled_before_dispatch: bool,
    #[serde(default)]
    context: Option<ReservationContext>,
    #[serde(default)]
    avatar_stop_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_session_id: Option<String>,
}

/// Immutable correlation facts retained with the original reservation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReservationContext {
    pub operation_kind: String,
    pub provider: String,
    pub model: String,
    pub representation: Option<String>,
    pub persona_id: String,
    pub persona_version: u64,
    pub currency: crate::tariffs::Currency,
    pub contract_evidence_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionBudget {
    limit: u64,
    #[serde(default)]
    currency: Option<crate::tariffs::Currency>,
    operations: BTreeMap<String, Reservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetDenial {
    InvalidOperation,
    DuplicateOperation,
    Exhausted,
    UnknownReservation,
    ConflictingReceipt,
    AboveReservation,
    InvalidLedger,
    CurrencyMismatch,
}

impl SessionBudget {
    #[must_use]
    pub fn new(limit: u64) -> Self {
        Self {
            limit,
            currency: None,
            operations: BTreeMap::new(),
        }
    }

    /// Create an explicitly denominated ledger in millionths of a currency unit.
    #[must_use]
    pub fn new_denominated(limit: u64, currency: crate::tariffs::Currency) -> Self {
        Self {
            currency: Some(currency),
            ..Self::new(limit)
        }
    }

    #[must_use]
    pub const fn currency(&self) -> Option<crate::tariffs::Currency> {
        self.currency
    }

    /// Reject ambiguous legacy balances and mismatched currency.
    /// # Errors
    /// Denies a ledger without an explicit denomination or with another currency.
    pub fn require_currency(&self, currency: crate::tariffs::Currency) -> Result<(), BudgetDenial> {
        if self.currency == Some(currency) {
            Ok(())
        } else {
            Err(BudgetDenial::CurrencyMismatch)
        }
    }

    /// Change the spending ceiling without discarding reservations or receipts.
    ///
    /// # Errors
    /// Denies a ceiling below existing confirmed or reserved usage.
    pub fn set_limit(&mut self, limit: u64) -> Result<(), BudgetDenial> {
        let used = self.limit - self.remaining()?;
        if limit < used {
            return Err(BudgetDenial::Exhausted);
        }
        self.limit = limit;
        Ok(())
    }

    /// Unknown provider outcomes remain reserved at their full upper bound.
    ///
    /// # Errors
    /// Denies corrupt or overflowing persisted accounting.
    pub fn remaining(&self) -> Result<u64, BudgetDenial> {
        let used = self.operations.values().try_fold(0_u64, |sum, entry| {
            if entry.maximum == 0 || entry.confirmed.is_some_and(|v| v > entry.maximum) {
                return Err(BudgetDenial::InvalidLedger);
            }
            if entry.cancelled_before_dispatch {
                if entry.confirmed.is_some()
                    || entry.avatar_session_id.is_some()
                    || entry.avatar_stop_confirmed
                {
                    return Err(BudgetDenial::InvalidLedger);
                }
                return Ok(sum);
            }
            sum.checked_add(entry.confirmed.unwrap_or(entry.maximum))
                .ok_or(BudgetDenial::InvalidLedger)
        })?;
        self.limit
            .checked_sub(used)
            .ok_or(BudgetDenial::InvalidLedger)
    }

    /// Separate confirmed charges from still outstanding reservations.
    ///
    /// # Errors
    /// Denies invalid persisted accounting.
    pub fn usage(&self) -> Result<(u64, u64), BudgetDenial> {
        self.remaining()?;
        let mut spent = 0_u64;
        let mut held = 0_u64;
        for entry in self.operations.values() {
            if entry.cancelled_before_dispatch {
                continue;
            }
            if let Some(amount) = entry.confirmed {
                spent = spent
                    .checked_add(amount)
                    .ok_or(BudgetDenial::InvalidLedger)?;
            } else {
                held = held
                    .checked_add(entry.maximum)
                    .ok_or(BudgetDenial::InvalidLedger)?;
            }
        }
        Ok((spent, held))
    }

    /// Reserve once; a repeated key never authorizes another external effect.
    /// Caller must serialize and durably commit before dispatch.
    ///
    /// # Errors
    /// Denies invalid identifiers, duplicates and insufficient funds.
    pub fn reserve(&mut self, operation: &str, maximum: u64) -> Result<(), BudgetDenial> {
        if operation.trim().is_empty() || maximum == 0 {
            return Err(BudgetDenial::InvalidOperation);
        }
        if self.operations.contains_key(operation) {
            return Err(BudgetDenial::DuplicateOperation);
        }
        if maximum > self.remaining()? {
            return Err(BudgetDenial::Exhausted);
        }
        self.operations.insert(
            operation.to_owned(),
            Reservation {
                maximum,
                confirmed: None,
                receipt_ref: None,
                cancelled_before_dispatch: false,
                context: None,
                avatar_stop_confirmed: false,
                avatar_session_id: None,
            },
        );
        Ok(())
    }

    /// Release a hold only when the runtime proves no provider call began.
    /// Keep the operation identity as a durable replay tombstone, not a receipt.
    /// # Errors
    /// Denies unknown, settled or allocated operations.
    pub fn cancel_before_dispatch(&mut self, operation: &str) -> Result<(), BudgetDenial> {
        let entry = self
            .operations
            .get_mut(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if entry.confirmed.is_some()
            || entry.avatar_session_id.is_some()
            || entry.avatar_stop_confirmed
        {
            return Err(BudgetDenial::ConflictingReceipt);
        }
        entry.cancelled_before_dispatch = true;
        Ok(())
    }

    /// Attach immutable correlation facts before committing provider admission.
    ///
    /// # Errors
    /// Denies missing reservations, invalid context or conflicting metadata.
    pub fn bind_context(
        &mut self,
        operation: &str,
        context: ReservationContext,
    ) -> Result<(), BudgetDenial> {
        self.require_currency(context.currency)?;
        self.require_outstanding(operation)?;
        if context.provider.trim().is_empty()
            || context.model.trim().is_empty()
            || context.persona_id.trim().is_empty()
            || context.persona_version == 0
            || context.contract_evidence_ref.trim().is_empty()
            || !matches!(
                context.operation_kind.as_str(),
                "llm" | "stt" | "tts" | "avatar"
            )
        {
            return Err(BudgetDenial::InvalidOperation);
        }
        let entry = self
            .operations
            .get_mut(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if let Some(previous) = &entry.context {
            if previous != &context {
                return Err(BudgetDenial::ConflictingReceipt);
            }
        } else {
            entry.context = Some(context);
        }
        Ok(())
    }

    /// Count legacy unresolved reservations that lack recoverable correlation.
    #[must_use]
    pub fn unbound_pending_count(&self) -> usize {
        self.operations
            .values()
            .filter(|entry| {
                !entry.cancelled_before_dispatch
                    && entry.confirmed.is_none()
                    && entry.context.is_none()
            })
            .count()
    }

    /// Count outstanding reservations by their current recovery gate.
    /// The counts are derived from the canonical ledger, never cached.
    /// # Errors
    /// Denies invalid accounting.
    pub fn pending_counts(&self) -> Result<(usize, usize, usize), BudgetDenial> {
        self.remaining()?;
        let mut unbound = 0;
        let mut awaiting_stop = 0;
        let mut awaiting_receipt = 0;
        for entry in self.operations.values() {
            if entry.confirmed.is_some() || entry.cancelled_before_dispatch {
                continue;
            }
            match &entry.context {
                None => unbound += 1,
                Some(context)
                    if context.operation_kind == "avatar" && !entry.avatar_stop_confirmed =>
                {
                    awaiting_stop += 1;
                }
                Some(_) => awaiting_receipt += 1,
            }
        }
        Ok((unbound, awaiting_stop, awaiting_receipt))
    }

    /// Read the original verified context, including already settled operations.
    #[must_use]
    pub fn reservation_context(&self, operation: &str) -> Option<&ReservationContext> {
        self.operations.get(operation)?.context.as_ref()
    }

    /// Enumerate recoverable reservations without releasing any held funds.
    pub fn pending_contexts(&self) -> impl Iterator<Item = (&str, u64, &ReservationContext)> {
        self.operations.iter().filter_map(|(id, entry)| {
            if entry.confirmed.is_none() && !entry.cancelled_before_dispatch {
                entry
                    .context
                    .as_ref()
                    .map(|context| (id.as_str(), entry.maximum, context))
            } else {
                None
            }
        })
    }

    /// Verify that the exact operation still has an outstanding reservation.
    ///
    /// # Errors
    /// Denies invalid ledgers, unknown operations and settled reservations.
    pub fn require_outstanding(&self, operation: &str) -> Result<(), BudgetDenial> {
        self.remaining()?;
        let entry = self
            .operations
            .get(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if entry.confirmed.is_some() || entry.cancelled_before_dispatch {
            return Err(BudgetDenial::ConflictingReceipt);
        }
        Ok(())
    }

    /// An outstanding financial hold does not authorize further media once
    /// the provider has confirmed STOP. Settlement may still be pending.
    /// # Errors
    /// Denies unknown, settled or durably stopped operations.
    pub fn require_continuable(&self, operation: &str) -> Result<(), BudgetDenial> {
        self.require_outstanding(operation)?;
        let entry = self
            .operations
            .get(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if entry.avatar_stop_confirmed {
            return Err(BudgetDenial::InvalidOperation);
        }
        Ok(())
    }

    /// Validate that pending billing is tied to durable recovery metadata.
    /// # Errors
    /// Denies missing reservations, invalid ledgers or absent correlation.
    pub fn require_recoverable_hold(&self, operation: &str) -> Result<(), BudgetDenial> {
        self.remaining()?;
        let entry = self
            .operations
            .get(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if !entry.cancelled_before_dispatch
            && (entry.confirmed.is_some() || entry.context.is_some())
        {
            Ok(())
        } else {
            Err(BudgetDenial::InvalidOperation)
        }
    }

    /// Read a previously confirmed charge for settlement-only retry.
    /// No outstanding reservation is released by this query.
    ///
    /// # Errors
    /// Denies an unknown operation or invalid ledger.
    pub fn confirmed_charge(&self, operation: &str) -> Result<Option<u64>, BudgetDenial> {
        self.remaining()?;
        self.operations
            .get(operation)
            .map(|entry| entry.confirmed)
            .ok_or(BudgetDenial::UnknownReservation)
    }

    /// Persist the remote identity before releasing an avatar handle.
    /// # Errors
    /// Denies unknown, stopped or conflicting reservations.
    pub fn bind_avatar_session(
        &mut self,
        operation: &str,
        session_id: &str,
    ) -> Result<(), BudgetDenial> {
        self.require_continuable(operation)?;
        if session_id.trim().is_empty()
            || session_id.len() > 256
            || session_id.chars().any(char::is_control)
        {
            return Err(BudgetDenial::InvalidOperation);
        }
        let entry = self
            .operations
            .get_mut(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if entry
            .context
            .as_ref()
            .is_none_or(|context| context.operation_kind != "avatar")
        {
            return Err(BudgetDenial::InvalidOperation);
        }
        match &entry.avatar_session_id {
            Some(previous) if previous != session_id => Err(BudgetDenial::ConflictingReceipt),
            Some(_) => Ok(()),
            None => {
                entry.avatar_session_id = Some(session_id.to_owned());
                Ok(())
            }
        }
    }

    /// Read the durable remote identity without exposing transport credentials.
    /// # Errors
    /// Denies unknown operations.
    pub fn avatar_session_id(&self, operation: &str) -> Result<Option<&str>, BudgetDenial> {
        self.operations
            .get(operation)
            .map(|entry| entry.avatar_session_id.as_deref())
            .ok_or(BudgetDenial::UnknownReservation)
    }

    /// Persist the exact avatar reservation's verified remote STOP before billing.
    /// No amount is inferred from media termination.
    /// # Errors
    /// Denies unknown reservations and non-avatar operations.
    pub fn confirm_avatar_stop(&mut self, operation: &str) -> Result<(), BudgetDenial> {
        let entry = self
            .operations
            .get_mut(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if entry
            .context
            .as_ref()
            .is_none_or(|context| context.operation_kind != "avatar")
        {
            return Err(BudgetDenial::InvalidOperation);
        }
        if entry.cancelled_before_dispatch {
            return Err(BudgetDenial::InvalidOperation);
        }
        entry.avatar_stop_confirmed = true;
        Ok(())
    }

    /// Whether a pending charge may enter receipt reconciliation.
    /// # Errors
    /// Denies unknown reservations.
    pub fn settlement_ready(&self, operation: &str) -> Result<bool, BudgetDenial> {
        let entry = self
            .operations
            .get(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        Ok(!entry.cancelled_before_dispatch
            && (entry.avatar_stop_confirmed
                || entry
                    .context
                    .as_ref()
                    .is_none_or(|context| context.operation_kind != "avatar")))
    }

    /// Check whether an exact provider receipt was consumed by another operation.
    #[must_use]
    pub fn receipt_used(&self, provider: &str, reference: &str, except: Option<&str>) -> bool {
        self.operations.iter().any(|(id, entry)| {
            except != Some(id.as_str())
                && entry.context.as_ref().is_some_and(|c| c.provider == provider)
                && entry.receipt_ref.as_deref() == Some(reference)
        })
    }

    /// Record an authenticated, final provider charge. Replaying the same
    /// receipt is harmless. An unknown outcome must not call this method.
    ///
    /// # Errors
    /// Denies missing reservations, conflicting or above-bound receipts.
    pub fn settle(&mut self, operation: &str, amount: u64) -> Result<(), BudgetDenial> {
        self.settle_with_receipt(operation, amount, None)
    }

    /// Atomically bind an optional verified receipt to the existing reservation.
    /// # Errors
    /// Rejects replay, inconsistent evidence and unready operations.
    pub fn settle_with_receipt(
        &mut self,
        operation: &str,
        amount: u64,
        receipt: Option<&str>,
    ) -> Result<(), BudgetDenial> {
        if let Some(reference) = receipt {
            let context = self
                .reservation_context(operation)
                .ok_or(BudgetDenial::InvalidOperation)?;
            if reference.is_empty()
                || reference.len() > 256
                || reference.trim() != reference
                || reference.chars().any(char::is_control)
                || self.receipt_used(&context.provider, reference, Some(operation))
            {
                return Err(BudgetDenial::ConflictingReceipt);
            }
        }
        if !self.settlement_ready(operation)? {
            return Err(BudgetDenial::ConflictingReceipt);
        }
        let entry = self
            .operations
            .get_mut(operation)
            .ok_or(BudgetDenial::UnknownReservation)?;
        if let Some(previous) = entry.confirmed {
            return if previous == amount && entry.receipt_ref.as_deref() == receipt {
                Ok(())
            } else {
                Err(BudgetDenial::ConflictingReceipt)
            };
        }
        if amount > entry.maximum {
            return Err(BudgetDenial::AboveReservation);
        }
        entry.confirmed = Some(amount);
        entry.receipt_ref = receipt.map(str::to_owned);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn undispatched_cancellation_retains_identity_without_claiming_a_receipt() {
        let mut budget = SessionBudget::new(100);
        budget.reserve("cancelled", 70).unwrap();
        budget.cancel_before_dispatch("cancelled").unwrap();
        budget.cancel_before_dispatch("cancelled").unwrap();
        let raw = serde_json::to_string(&budget).unwrap();
        let mut restored: SessionBudget = serde_json::from_str(&raw).unwrap();
        assert_eq!(restored.usage(), Ok((0, 0)));
        assert_eq!(restored.remaining(), Ok(100));
        assert_eq!(restored.pending_counts(), Ok((0, 0, 0)));
        assert!(restored.reserve("cancelled", 70).is_err());
        assert!(restored.require_continuable("cancelled").is_err());
        assert!(restored.settle("cancelled", 0).is_err());
    }

    #[test]
    fn avatar_receipt_waits_for_durable_stop() {
        let currency = crate::tariffs::Currency::USD;
        let mut budget = SessionBudget::new_denominated(100, currency);
        budget.reserve("video", 80).unwrap();
        budget
            .bind_context(
                "video",
                ReservationContext {
                    operation_kind: "avatar".into(),
                    provider: "rt1-operation-worker".into(),
                    model: "durable-aiortc-pcm".into(),
                    representation: None,
                    persona_id: "persona".into(),
                    persona_version: 1,
                    currency,
                    contract_evidence_ref: "verified-contract".into(),
                },
            )
            .unwrap();
        assert_eq!(budget.settlement_ready("video"), Ok(false));
        assert_eq!(budget.pending_counts(), Ok((0, 1, 0)));
        assert_eq!(
            budget.settle("video", 20),
            Err(BudgetDenial::ConflictingReceipt)
        );
        assert_eq!(budget.usage(), Ok((0, 80)));
        assert_eq!(budget.require_continuable("video"), Ok(()));
        budget.bind_avatar_session("video", "sender-a").unwrap();
        assert_eq!(
            budget.bind_avatar_session("video", "sender-b"),
            Err(BudgetDenial::ConflictingReceipt)
        );
        budget.confirm_avatar_stop("video").unwrap();
        let raw = serde_json::to_string(&budget).unwrap();
        let mut restored: SessionBudget = serde_json::from_str(&raw).unwrap();
        assert_eq!(restored.settlement_ready("video"), Ok(true));
        assert_eq!(restored.avatar_session_id("video"), Ok(Some("sender-a")));
        assert_eq!(restored.pending_counts(), Ok((0, 0, 1)));
        assert_eq!(restored.require_outstanding("video"), Ok(()));
        assert_eq!(
            restored.require_continuable("video"),
            Err(BudgetDenial::InvalidOperation)
        );
        assert_eq!(
            restored.settle("video", 81),
            Err(BudgetDenial::AboveReservation)
        );
        restored.settle("video", 20).unwrap();
        restored.settle("video", 20).unwrap();
        assert_eq!(restored.usage(), Ok((20, 0)));
        assert_eq!(restored.pending_counts(), Ok((0, 0, 0)));
        assert_eq!(restored.remaining(), Ok(80));
    }

    #[test]
    fn unknown_outcomes_retain_funds_and_retries_never_dispatch_twice() {
        let mut budget = SessionBudget::new(100);
        assert_eq!(budget.reserve("a", 70), Ok(()));
        assert_eq!(
            budget.reserve("a", 70),
            Err(BudgetDenial::DuplicateOperation)
        );
        assert_eq!(budget.reserve("b", 31), Err(BudgetDenial::Exhausted));
        let raw = serde_json::to_string(&budget).unwrap();
        let mut budget: SessionBudget = serde_json::from_str(&raw).unwrap();
        assert_eq!(budget.remaining(), Ok(30));
        assert_eq!(budget.usage(), Ok((0, 70)));
        assert_eq!(budget.settle("a", 71), Err(BudgetDenial::AboveReservation));
        assert_eq!(budget.require_outstanding("a"), Ok(()));
        assert_eq!(budget.settle("a", 20), Ok(()));
        assert_eq!(
            budget.require_outstanding("a"),
            Err(BudgetDenial::ConflictingReceipt)
        );
        assert_eq!(budget.settle("a", 20), Ok(()));
        assert_eq!(
            budget.settle("a", 21),
            Err(BudgetDenial::ConflictingReceipt)
        );
        assert_eq!(budget.reserve("b", 80), Ok(()));
        assert_eq!(budget.remaining(), Ok(0));
        assert_eq!(budget.usage(), Ok((20, 80)));
    }
}
