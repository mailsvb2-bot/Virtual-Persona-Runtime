use super::VerifiedProviderQuote;

/// Provider-specific pricing and receipt verification, without owning balances.
pub trait VerifiedProviderPricing: std::fmt::Debug + Send + Sync {
    /// Exact preallocated media operation identity for the financial hold.
    fn avatar_operation_id(&self) -> Option<&str> {
        None
    }

    fn dispatch_limit(
        &self,
        _operation: vpr_runtime::ProviderOperation,
        _provider: &vpr_integration::ProviderDescriptor,
    ) -> Option<vpr_integration::FinancialDispatchLimit> {
        None
    }

    /// Stable evidence reference of the verified tariff used for recovery.
    fn contract_evidence_ref(
        &self,
        _operation: vpr_runtime::ProviderOperation,
        _provider: &vpr_integration::ProviderDescriptor,
    ) -> Option<&str> {
        None
    }

    /// Only explicitly verified complete tariffs may settle without a provider receipt.
    fn allows_tariff_settlement(
        &self,
        _operation: vpr_runtime::ProviderOperation,
        _provider: &vpr_integration::ProviderDescriptor,
    ) -> bool {
        false
    }

    /// Return a verified upper bound for the complete operation.
    ///
    /// # Errors
    /// Denies unknown pricing or unbounded operations.
    fn quote(
        &self,
        operation: vpr_runtime::ProviderOperation,
        provider: &vpr_integration::ProviderDescriptor,
    ) -> Result<VerifiedProviderQuote, vpr_runtime::RuntimeDenyReason>;

    /// Authenticate and convert the final charge to ledger units.
    ///
    /// # Errors
    /// Denies unverified or inconsistent receipts.
    fn confirmed_charge(
        &self,
        operation_id: &str,
        provider: &vpr_integration::ProviderDescriptor,
        evidence: &vpr_integration::UsageEvidence,
    ) -> Result<u64, vpr_runtime::RuntimeDenyReason>;

    /// An explicitly supported asynchronous receipt may still be pending.
    /// Missing or invalid evidence is otherwise a hard denial.
    /// # Errors
    /// Denies inconsistent, unauthenticated or unavailable financial evidence.
    fn final_charge_or_pending(
        &self,
        operation_id: &str,
        operation: vpr_runtime::ProviderOperation,
        provider: &vpr_integration::ProviderDescriptor,
        currency: vpr_policy::tariffs::Currency,
        evidence: &vpr_integration::UsageEvidence,
    ) -> Result<Option<u64>, vpr_runtime::RuntimeDenyReason> {
        self.confirmed_reserved_charge(operation_id, operation, provider, currency, evidence)
            .map(Some)
    }

    /// Preserve the verified receipt identity through settlement.
    /// # Errors
    /// Denies inconsistent or unavailable evidence.
    fn final_receipt_or_pending(
        &self,
        operation_id: &str,
        operation: vpr_runtime::ProviderOperation,
        provider: &vpr_integration::ProviderDescriptor,
        currency: vpr_policy::tariffs::Currency,
        evidence: &vpr_integration::UsageEvidence,
    ) -> Result<Option<(u64, Option<String>)>, vpr_runtime::RuntimeDenyReason> {
        self.final_charge_or_pending(operation_id, operation, provider, currency, evidence)
            .map(|charge| charge.map(|amount| (amount, None)))
    }

    /// Confirm the exact reserved operation, including its original currency.
    ///
    /// # Errors
    /// Denies absent or inconsistent provider evidence.
    fn confirmed_reserved_charge(
        &self,
        operation_id: &str,
        _operation: vpr_runtime::ProviderOperation,
        provider: &vpr_integration::ProviderDescriptor,
        _currency: vpr_policy::tariffs::Currency,
        evidence: &vpr_integration::UsageEvidence,
    ) -> Result<u64, vpr_runtime::RuntimeDenyReason> {
        if evidence.provider_charge_microunits.is_none() {
            return Err(vpr_runtime::RuntimeDenyReason::EgressDenied);
        }
        self.confirmed_charge(operation_id, provider, evidence)
    }
}
