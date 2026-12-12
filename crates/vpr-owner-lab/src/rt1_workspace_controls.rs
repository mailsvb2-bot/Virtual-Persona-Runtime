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
            authority: AccountingAuthority::Visitor(permit),
            pricing,
        }))
    }

    /// Authorize an owner-only private preview with the existing owner credential.
    /// # Errors
    /// Denies mismatched primary Persona, invalid credentials or unavailable storage.
    pub fn private_provider_accounting(
        self: &std::sync::Arc<Self>,
        owner_token: String,
        identity: (&str, u64),
        pricing: std::sync::Arc<dyn VerifiedProviderPricing>,
    ) -> Result<std::sync::Arc<dyn vpr_runtime::ProviderAccounting>, String> {
        let binding = self.private_owner_binding(&owner_token)?;
        if binding.persona_id != identity.0 || binding.persona_version != identity.1 {
            return Err("private owner identity mismatch".into());
        }
        Ok(std::sync::Arc::new(OwnerProviderAccounting {
            workspace: std::sync::Arc::clone(self),
            bearer_token: owner_token,
            authority: AccountingAuthority::Private {
                owner_id: binding.owner_id,
                persona_id: binding.persona_id,
                version: binding.persona_version,
            },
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
        context: Option<(&str, &vpr_integration::ProviderDescriptor, &str, bool)>,
        register: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.admit_provider_for_authority(
            bearer_token,
            &AccountingAuthority::Visitor(permit.clone()),
            scope,
            context,
            register,
        )
    }

    fn admit_provider_for_authority<T>(
        &self,
        bearer_token: &str,
        authority: &AccountingAuthority,
        scope: Option<&VerifiedProviderScope<'_>>,
        context: Option<(&str, &vpr_integration::ProviderDescriptor, &str, bool)>,
        register: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let now = server_now_millis()?;
        let (workspace, persona_id, version, usage) =
            authority.authorize(&record, bearer_token, now)?;
        let controlled =
            workspace.session_budget.is_some() || !workspace.representation_rights.is_empty();
        let private = matches!(authority, AccountingAuthority::Private { .. });
        if !private && !controlled && scope.is_none() {
            return register();
        }
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == authority.owner_id())
        {
            record
                .workspace
                .as_mut()
                .ok_or("provider owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(authority.owner_id())
                .ok_or("provider owner not found")?
                .workspace
        };
        if private && context.is_none() {
            return Err("RT1_PROVIDER_CONTEXT_REQUIRED".into());
        }
        require_verified_provider_scope(workspace, &persona_id, now, scope, usage)?;
        if let Some(context) = context {
            let scope = scope.ok_or("RT1_PROVIDER_CONTEXT_REQUIRED")?;
            bind_verified_provider_context(workspace, &persona_id, version, scope, context)?;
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
        workspace.preparation.revoke_reference(representation_id)?;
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
        self.settle_provider_receipt(owner_id, operation, amount, None)
    }

    /// Settle verified billing evidence in the same transaction across all owners.
    /// # Errors
    /// Rejects conflicting provider receipt identity or invalid reservations.
    pub(crate) fn settle_provider_receipt(
        &self,
        owner_id: &str,
        operation: &str,
        amount: u64,
        receipt: Option<&str>,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        if let Some(reference) = receipt {
            let mut workspaces = record.workspace.iter().chain(
                record
                    .additional_owner_personas
                    .values()
                    .map(|entry| &entry.workspace),
            );
            let provider = workspaces
                .clone()
                .find(|workspace| workspace.owner_id == owner_id)
                .and_then(|workspace| workspace.session_budget.as_ref())
                .and_then(|budget| budget.reservation_context(operation))
                .map(|context| context.provider.as_str())
                .ok_or("RT1_BUDGET_UNKNOWN_RESERVATION")?;
            if workspaces.any(|workspace| {
                workspace.session_budget.as_ref().is_some_and(|budget| {
                    let except = (workspace.owner_id == owner_id).then_some(operation);
                    budget.receipt_used(provider, reference, except)
                })
            }) {
                return Err("RT1_BUDGET_CONFLICTING_RECEIPT".into());
            }
        }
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
        let budget = workspace
            .session_budget
            .as_mut()
            .ok_or("RT1_BUDGET_REQUIRED")?;
        if budget
            .reservation_context(operation)
            .is_some_and(|context| {
                matches!(
                    context.operation_kind.as_str(),
                    "voice_preparation" | "appearance_preparation"
                )
            })
            && workspace.preparation.find(operation).is_none_or(|attempt| {
                attempt.dispatch_unresolved
                    && !budget
                        .reservation_context(operation)
                        .is_some_and(|context| {
                            ((context.provider == "musetalk-v15" && attempt.musetalk_candidate())
                                || (context.provider == "elevenlabs"
                                    && attempt.external_voice_candidate()))
                                && context.representation.as_deref()
                                    == Some(attempt.reference.sha256.as_str())
                        })
            })
        {
            return Err("RT1_PREPARATION_SETTLEMENT_UNRESOLVED".into());
        }
        budget
            .settle_with_receipt(operation, amount, receipt)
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
    usage: vpr_policy::representation_rights::RightsUse,
) -> Result<(), String> {
    let scope = scope.ok_or("RT1_PROVIDER_COST_AND_REPRESENTATION_UNVERIFIED")?;
    reserve_for_use(workspace, persona_id, now, scope, usage)
}

fn reserve_for_use(
    workspace: &mut crate::rt1_workspace::OwnerWorkspaceRecord,
    persona_id: &str,
    now: u64,
    scope: &VerifiedProviderScope<'_>,
    usage: vpr_policy::representation_rights::RightsUse,
) -> Result<(), String> {
    if workspace.representation_rights.is_empty() {
        return Err("RT1_REPRESENTATION_RIGHTS_REQUIRED".into());
    }
    require_representation_rights_for_use(workspace, persona_id, now, scope, usage)?;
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

fn require_representation_rights_for_use(
    workspace: &crate::rt1_workspace::OwnerWorkspaceRecord,
    persona_id: &str,
    now: u64,
    scope: &VerifiedProviderScope<'_>,
    usage: vpr_policy::representation_rights::RightsUse,
) -> Result<(), String> {
    use vpr_policy::representation_rights::RightsRequest;
    if scope.representations.is_empty() {
        return Err("RT1_REPRESENTATION_SCOPE_REQUIRED".into());
    }
    for &(representation_id, kind) in scope.representations {
        let request = RightsRequest {
            owner_id: &workspace.owner_id,
            persona_id,
            representation_id,
            kind,
            usage,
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

pub(super) fn bind_verified_provider_context(
    workspace: &mut crate::rt1_workspace::OwnerWorkspaceRecord,
    persona_id: &str,
    version: u64,
    scope: &VerifiedProviderScope<'_>,
    context: (&str, &vpr_integration::ProviderDescriptor, &str, bool),
) -> Result<(), String> {
    let (kind, provider, contract, tariff_settlement_allowed) = context;
    workspace
        .session_budget
        .as_mut()
        .ok_or("RT1_BUDGET_REQUIRED")?
        .bind_context_with_policy(
            scope.operation,
            vpr_policy::session_budget::ReservationContext {
                operation_kind: kind.to_owned(),
                provider: provider.provider.clone(),
                model: provider.model.clone(),
                representation: provider.representation.clone(),
                persona_id: persona_id.to_owned(),
                persona_version: version,
                currency: scope.currency,
                contract_evidence_ref: contract.to_owned(),
            },
            tariff_settlement_allowed,
        )
        .map_err(|_| "RT1_BUDGET_CONTEXT_DENIED".into())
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

#[path = "rt1_provider_accounting.rs"]
mod accounting;
use accounting::{AccountingAuthority, OwnerProviderAccounting};
