//! Owner controls using the existing canonical workspace transaction.
use super::{
    Rt1WorkspaceService, authenticated_owner_workspace_mut, published_visitor_workspace,
    required_persona, server_now_millis,
};
use crate::persona_persistence::commit_current_record;
use crate::persona_transaction;
use crate::rt1_visitor_session_manager::{PendingVisitorRevocations, VisitorSessionManager};
use vpr_policy::publication_lifecycle::VisitorPermit;

impl Rt1WorkspaceService {
    /// Construct accounting from an authenticated visitor and trusted server pricing.
    ///
    /// # Errors
    /// Denies stale or invalid publication authority.
    pub fn provider_accounting(
        self: &std::sync::Arc<Self>,
        bearer_token: String,
        pricing: std::sync::Arc<dyn VerifiedProviderPricing>,
    ) -> Result<std::sync::Arc<dyn vpr_runtime::ProviderAccounting>, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let permit = self.admit_visitor_turn(&bearer_token, server_now_millis()?)?;
        Ok(std::sync::Arc::new(OwnerProviderAccounting {
            workspace: std::sync::Arc::clone(self),
            bearer_token,
            permit,
            pricing,
        }))
    }

    pub(crate) fn visitor_requires_accounting(&self, token: &str) -> Result<bool, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let record = required_persona()?;
        let permit = super::admit_visitor_in_record(&record, token, server_now_millis()?)?;
        let (workspace, _, _) = published_visitor_workspace(&record, &permit)?;
        Ok(workspace.session_budget.is_some() || !workspace.representation_rights.is_empty())
    }

    /// The scope must come from the trusted provider dispatcher, never HTTP.
    /// The reservation is durable before the local lease can escape.
    pub(crate) fn admit_scoped_provider_egress<T>(
        &self,
        bearer_token: &str,
        permit: &VisitorPermit,
        scope: Option<&VerifiedProviderScope<'_>>,
        register: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.admit_provider_with_context(bearer_token, permit, scope, None, register)
    }

    fn admit_provider_with_context<T>(
        &self,
        bearer_token: &str,
        permit: &VisitorPermit,
        scope: Option<&VerifiedProviderScope<'_>>,
        context: Option<(&str, &vpr_integration::ProviderDescriptor, &str)>,
        register: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, persona_id, version) = published_visitor_workspace(&record, permit)?;
        let now = server_now_millis()?;
        workspace.authorize_visitor(bearer_token, permit, persona_id, version, now)?;
        let controlled =
            workspace.session_budget.is_some() || !workspace.representation_rights.is_empty();
        if !controlled && scope.is_none() {
            return register();
        }
        let persona_id = persona_id.to_owned();
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == permit.owner_id())
        {
            record.workspace.as_mut().ok_or("visitor owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(permit.owner_id())
                .ok_or("visitor owner not found")?
                .workspace
        };
        require_verified_provider_scope(workspace, &persona_id, now, scope)?;
        if let Some((kind, provider, contract)) = context {
            let scope = scope.ok_or("RT1_PROVIDER_CONTEXT_REQUIRED")?;
            workspace
                .session_budget
                .as_mut()
                .ok_or("RT1_BUDGET_REQUIRED")?
                .bind_context(
                    scope.operation,
                    vpr_policy::session_budget::ReservationContext {
                        operation_kind: kind.to_owned(),
                        provider: provider.provider.clone(),
                        model: provider.model.clone(),
                        representation: provider.representation.clone(),
                        persona_id,
                        persona_version: version,
                        currency: scope.currency,
                        contract_evidence_ref: contract.to_owned(),
                    },
                )
                .map_err(|_| "RT1_BUDGET_CONTEXT_DENIED")?;
        }
        // Local registration is reversible through Drop; no network I/O here.
        let lease = register()?;
        commit_current_record(&record)?;
        Ok(lease)
    }

    // A local visitor lease does not authorize external provider I/O.
    // Only the canonical engine with accounting attached may use this path.
    pub(crate) fn admit_accounted_local_egress<T>(
        &self,
        bearer_token: &str,
        permit: &VisitorPermit,
        register: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let record = required_persona()?;
        let (workspace, persona_id, version) = published_visitor_workspace(&record, permit)?;
        workspace.authorize_visitor(
            bearer_token,
            permit,
            persona_id,
            version,
            server_now_millis()?,
        )?;
        if workspace.session_budget.is_none() || workspace.representation_rights.is_empty() {
            return Err("RT1_ACCOUNTING_CONTROLS_REQUIRED".into());
        }
        register()
    }

    /// Persist an owner-selected ceiling in the canonical Persona transaction.
    /// Existing reservations cannot be discarded by changing the ceiling.
    ///
    /// # Errors
    /// Denies stale Persona, invalid owner, or a ceiling below committed usage.
    pub fn set_budget_limit(
        &self,
        owner_token: &str,
        expected_persona_version: u64,
        limit: u64,
        currency: vpr_policy::tariffs::Currency,
    ) -> Result<(), String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, version) = authenticated_owner_workspace_mut(&mut record, owner_token)?;
        if version != expected_persona_version {
            return Err("STALE_PERSONA_VERSION".into());
        }
        // A newly enabled budget cannot account for already-running provider
        // sessions. Require the owner to pause first, then republish.
        if workspace.session_budget.is_none()
            && matches!(
                workspace.status(),
                Some(vpr_policy::publication_lifecycle::PublicationStatus::Published)
            )
        {
            return Err("RT1_BUDGET_ENABLE_REQUIRES_PAUSE".into());
        }
        match &mut workspace.session_budget {
            Some(budget) => {
                budget
                    .require_currency(currency)
                    .map_err(|_| "RT1_BUDGET_CURRENCY_MISMATCH")?;
                budget
                    .set_limit(limit)
                    .map_err(|_| "RT1_BUDGET_LIMIT_BELOW_USAGE")?;
            }
            None => {
                workspace.session_budget = Some(
                    vpr_policy::session_budget::SessionBudget::new_denominated(limit, currency),
                );
            }
        }
        commit_current_record(&record)
    }

    /// Withdraw every grant for this representation and invalidate the existing
    /// publication in the same commit, before draining exact-owner sessions.
    ///
    /// # Errors
    /// Denies invalid owner, stale Persona, unknown representation or write failure.
    pub(crate) fn revoke_representation(
        &self,
        owner_token: &str,
        expected_persona_version: u64,
        representation_id: &str,
        visitors: &VisitorSessionManager,
    ) -> Result<PendingVisitorRevocations, String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, version) = authenticated_owner_workspace_mut(&mut record, owner_token)?;
        if version != expected_persona_version {
            return Err("STALE_PERSONA_VERSION".into());
        }
        if representation_id.trim().is_empty()
            || !workspace
                .representation_rights
                .iter()
                .any(|grant| grant.representation_id == representation_id)
        {
            return Err("RT1_REPRESENTATION_NOT_FOUND".into());
        }
        for grant in &mut workspace.representation_rights {
            if grant.representation_id == representation_id {
                grant.revoked = true;
            }
        }
        if matches!(
            workspace.status(),
            Some(vpr_policy::publication_lifecycle::PublicationStatus::Published)
        ) {
            workspace.pause(owner_token)?;
        }
        let owner_id = workspace.owner_id.clone();
        commit_current_record(&record)?;
        Ok(visitors.take_for_revocation_for_owner(&owner_id))
    }

    /// Record verified avatar STOP in the same canonical owner transaction.
    pub(super) fn confirm_avatar_budget_stop(
        &self,
        owner_id: &str,
        operation: &str,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == owner_id)
        {
            record
                .workspace
                .as_mut()
                .ok_or("provider owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(owner_id)
                .ok_or("provider owner not found")?
                .workspace
        };
        workspace
            .session_budget
            .as_mut()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .confirm_avatar_stop(operation)
            .map_err(|_| "RT1_AVATAR_STOP_RECORD_DENIED".to_owned())?;
        commit_current_record(&record)
    }

    /// Settle an existing reservation from a trusted provider receipt, even
    /// after visitor revocation. Never use a browser-supplied amount.
    /// The caller must authenticate the receipt and bind it to the operation.
    ///
    /// # Errors
    /// Denies unknown owners, reservations and conflicting charges.
    pub fn settle_provider_charge(
        &self,
        owner_id: &str,
        operation: &str,
        amount: u64,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == owner_id)
        {
            record
                .workspace
                .as_mut()
                .ok_or("provider owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(owner_id)
                .ok_or("provider owner not found")?
                .workspace
        };
        workspace
            .session_budget
            .as_mut()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .settle(operation, amount)
            .map_err(|error| {
                use vpr_policy::session_budget::BudgetDenial;
                match error {
                    BudgetDenial::UnknownReservation => "RT1_BUDGET_UNKNOWN_RESERVATION",
                    BudgetDenial::ConflictingReceipt => "RT1_BUDGET_CONFLICTING_RECEIPT",
                    BudgetDenial::AboveReservation => "RT1_BUDGET_ABOVE_RESERVATION",
                    _ => "RT1_BUDGET_SETTLEMENT_DENIED",
                }
                .to_owned()
            })?;
        commit_current_record(&record)
    }
}

/// Trusted dispatcher inputs for one bounded operation. The dispatcher must
/// bind the identifiers and maximum charge to the actual provider request.
pub(crate) struct VerifiedProviderScope<'a> {
    pub operation: &'a str,
    pub maximum_charge: u64,
    pub currency: vpr_policy::tariffs::Currency,
    pub representations: &'a [(
        &'a str,
        vpr_policy::representation_rights::RepresentationKind,
    )],
    pub commercial: bool,
    pub territory: Option<&'a str>,
}

/// Validate all requested representations and reserve the upper bound in the
/// same canonical owner record. The caller must commit before provider I/O.
pub(super) fn require_verified_provider_scope(
    workspace: &mut crate::rt1_workspace::OwnerWorkspaceRecord,
    persona_id: &str,
    now: u64,
    scope: Option<&VerifiedProviderScope<'_>>,
) -> Result<(), String> {
    if workspace.representation_rights.is_empty() {
        return Err("RT1_REPRESENTATION_RIGHTS_REQUIRED".into());
    }
    let scope = scope.ok_or("RT1_PROVIDER_COST_AND_REPRESENTATION_UNVERIFIED")?;
    require_representation_rights(workspace, persona_id, now, scope)?;
    let budget = workspace
        .session_budget
        .as_mut()
        .ok_or("RT1_BUDGET_REQUIRED")?;
    budget
        .require_currency(scope.currency)
        .map_err(|_| "RT1_BUDGET_CURRENCY_MISMATCH")?;
    budget
        .reserve(scope.operation, scope.maximum_charge)
        .map_err(|error| {
            use vpr_policy::session_budget::BudgetDenial;
            match error {
                BudgetDenial::Exhausted => "RT1_BUDGET_EXHAUSTED",
                BudgetDenial::DuplicateOperation => "RT1_BUDGET_DUPLICATE_OPERATION",
                _ => "RT1_BUDGET_RESERVATION_DENIED",
            }
            .into()
        })
}

fn require_representation_rights(
    workspace: &crate::rt1_workspace::OwnerWorkspaceRecord,
    persona_id: &str,
    now: u64,
    scope: &VerifiedProviderScope<'_>,
) -> Result<(), String> {
    use vpr_policy::representation_rights::{RightsRequest, RightsUse};
    if scope.representations.is_empty() {
        return Err("RT1_REPRESENTATION_SCOPE_REQUIRED".into());
    }
    for &(representation_id, kind) in scope.representations {
        let request = RightsRequest {
            owner_id: &workspace.owner_id,
            persona_id,
            representation_id,
            kind,
            usage: RightsUse::PublicInteraction,
            commercial: scope.commercial,
            territory: scope.territory,
            now_millis: now,
        };
        if !workspace
            .representation_rights
            .iter()
            .any(|grant| grant.authorize(&request).is_ok())
        {
            return Err("RT1_REPRESENTATION_SCOPE_DENIED".into());
        }
    }
    Ok(())
}

/// Trusted server-verified quote in the existing ledger denomination.
pub struct VerifiedProviderQuote {
    pub maximum_charge: u64,
    pub currency: vpr_policy::tariffs::Currency,
    pub representations: Vec<(
        String,
        vpr_policy::representation_rights::RepresentationKind,
    )>,
    pub commercial: bool,
    pub territory: Option<String>,
}

#[path = "rt1_verified_pricing.rs"]
mod verified_pricing;
pub use verified_pricing::VerifiedProviderPricing;

struct OwnerProviderAccounting {
    workspace: std::sync::Arc<Rt1WorkspaceService>,
    bearer_token: String,
    permit: VisitorPermit,
    pricing: std::sync::Arc<dyn VerifiedProviderPricing>,
}

impl std::fmt::Debug for OwnerProviderAccounting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnerProviderAccounting")
            .finish_non_exhaustive()
    }
}

struct OwnerProviderReservation {
    workspace: std::sync::Arc<Rt1WorkspaceService>,
    owner_id: String,
    bearer_token: String,
    permit: VisitorPermit,
    quote: VerifiedProviderQuote,
    operation_id: String,
    operation: vpr_runtime::ProviderOperation,
    provider: vpr_integration::ProviderDescriptor,
    pricing: std::sync::Arc<dyn VerifiedProviderPricing>,
}

impl std::fmt::Debug for OwnerProviderReservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnerProviderReservation")
            .finish_non_exhaustive()
    }
}

impl vpr_runtime::ProviderAccounting for OwnerProviderAccounting {
    fn reserve(
        &self,
        operation: vpr_runtime::ProviderOperation,
        provider: &vpr_integration::ProviderDescriptor,
    ) -> Result<Box<dyn vpr_runtime::ProviderReservation>, vpr_runtime::RuntimeDenyReason> {
        use vpr_runtime::RuntimeDenyReason;
        let quote = self.pricing.quote(operation, provider)?;
        if operation == vpr_runtime::ProviderOperation::Avatar
            && self.pricing.contract_evidence_ref(operation, provider).is_none()
        {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| RuntimeDenyReason::InternalError)?;
        let operation_id = format!("{:032x}", u128::from_be_bytes(nonce));
        let representations = quote
            .representations
            .iter()
            .map(|(id, kind)| (id.as_str(), *kind))
            .collect::<Vec<_>>();
        let scope = VerifiedProviderScope {
            operation: &operation_id,
            maximum_charge: quote.maximum_charge,
            currency: quote.currency,
            representations: &representations,
            commercial: quote.commercial,
            territory: quote.territory.as_deref(),
        };
        let kind = match operation {
            vpr_runtime::ProviderOperation::Llm => "llm",
            vpr_runtime::ProviderOperation::Stt => "stt",
            vpr_runtime::ProviderOperation::Tts => "tts",
            vpr_runtime::ProviderOperation::Avatar => "avatar",
        };
        let context = self
            .pricing
            .contract_evidence_ref(operation, provider)
            .map(|reference| (kind, provider, reference));
        self.workspace
            .admit_provider_with_context(
                &self.bearer_token,
                &self.permit,
                Some(&scope),
                context,
                || Ok(()),
            )
            .map_err(|_| RuntimeDenyReason::EgressDenied)?;
        Ok(Box::new(OwnerProviderReservation {
            workspace: std::sync::Arc::clone(&self.workspace),
            owner_id: self.permit.owner_id().to_owned(),
            bearer_token: self.bearer_token.clone(),
            permit: self.permit.clone(),
            quote,
            operation_id,
            operation,
            provider: provider.clone(),
            pricing: std::sync::Arc::clone(&self.pricing),
        }))
    }
}

impl vpr_runtime::ProviderReservation for OwnerProviderReservation {
    fn dispatch_limit(&self) -> Option<vpr_integration::FinancialDispatchLimit> {
        self.pricing.dispatch_limit(self.operation, &self.provider)
    }

    fn operation_id(&self) -> Option<&str> {
        Some(&self.operation_id)
    }

    fn confirmed_charge(&self) -> Result<Option<u64>, vpr_runtime::RuntimeDenyReason> {
        self.workspace
            .confirmed_budget_charge(&self.owner_id, &self.operation_id)
            .map_err(|_| vpr_runtime::RuntimeDenyReason::EgressDenied)
    }

    fn authorize_continuation(&self) -> Result<(), vpr_runtime::RuntimeDenyReason> {
        self.check_continuation()
            .map_err(|_| vpr_runtime::RuntimeDenyReason::EgressDenied)
    }

    fn confirm_avatar_stop(&self) -> Result<(), vpr_runtime::RuntimeDenyReason> {
        if self.operation != vpr_runtime::ProviderOperation::Avatar {
            return Err(vpr_runtime::RuntimeDenyReason::EgressDenied);
        }
        self.workspace
            .confirm_avatar_budget_stop(&self.owner_id, &self.operation_id)
            .map_err(|_| vpr_runtime::RuntimeDenyReason::EgressDenied)
    }

    fn settle(
        &self,
        evidence: &vpr_integration::UsageEvidence,
    ) -> Result<(), vpr_runtime::RuntimeDenyReason> {
        use vpr_runtime::RuntimeDenyReason;
        if let Some(amount) = self.confirmed_charge()? {
            if evidence
                .provider_charge_microunits
                .is_some_and(|charge| charge != amount)
            {
                return Err(RuntimeDenyReason::EgressDenied);
            }
            return Ok(());
        }
        let Some(amount) = self.pricing.final_charge_or_pending(
            &self.operation_id,
            self.operation,
            &self.provider,
            self.quote.currency,
            evidence,
        )?
        else {
            // The original durable upper bound stays fully reserved.
            return self
                .workspace
                .require_recoverable_budget_hold(&self.owner_id, &self.operation_id)
                .map_err(|_| RuntimeDenyReason::EgressDenied);
        };
        if amount > self.quote.maximum_charge {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        self.workspace
            .settle_provider_charge(&self.owner_id, &self.operation_id, amount)
            .map_err(|_| RuntimeDenyReason::EgressDenied)
    }
}

impl OwnerProviderReservation {
    fn check_continuation(&self) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.workspace.transaction)?;
        let record = required_persona()?;
        let (workspace, persona_id, version) = published_visitor_workspace(&record, &self.permit)?;
        let now = server_now_millis()?;
        workspace.authorize_visitor(&self.bearer_token, &self.permit, persona_id, version, now)?;
        let representations = self
            .quote
            .representations
            .iter()
            .map(|(id, kind)| (id.as_str(), *kind))
            .collect::<Vec<_>>();
        let scope = VerifiedProviderScope {
            operation: &self.operation_id,
            maximum_charge: self.quote.maximum_charge,
            currency: self.quote.currency,
            representations: &representations,
            commercial: self.quote.commercial,
            territory: self.quote.territory.as_deref(),
        };
        require_representation_rights(workspace, persona_id, now, &scope)?;
        workspace
            .session_budget
            .as_ref()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .require_outstanding(&self.operation_id)
            .map_err(|_| "RT1_BUDGET_RESERVATION_DENIED".into())
    }
}
