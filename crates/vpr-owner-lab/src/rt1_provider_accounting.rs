use super::{
    Rt1WorkspaceService, VerifiedProviderPricing, VerifiedProviderQuote, VerifiedProviderScope,
    VisitorPermit, commit_current_record, persona_transaction, published_visitor_workspace,
    require_representation_rights_for_use, required_persona, reserve_for_use, server_now_millis,
};
use vpr_policy::representation_rights::RightsUse;

#[derive(Clone)]
pub(super) enum AccountingAuthority {
    Visitor(VisitorPermit),
    Private {
        owner_id: String,
        persona_id: String,
        version: u64,
    },
}

impl AccountingAuthority {
    fn owner_id(&self) -> &str {
        match self {
            Self::Visitor(permit) => permit.owner_id(),
            Self::Private { owner_id, .. } => owner_id,
        }
    }

    fn authorize<'a>(
        &self,
        record: &'a crate::persona_persistence::PersistedPersonaV2,
        token: &str,
        now: u64,
    ) -> Result<
        (
            &'a crate::rt1_workspace::OwnerWorkspaceRecord,
            String,
            RightsUse,
        ),
        String,
    > {
        match self {
            Self::Visitor(permit) => {
                let (workspace, id, version) = published_visitor_workspace(record, permit)?;
                workspace.authorize_visitor(token, permit, id, version, now)?;
                Ok((workspace, id.to_owned(), RightsUse::PublicInteraction))
            }
            Self::Private {
                owner_id,
                persona_id,
                version,
            } => {
                let workspace = record
                    .workspace
                    .as_ref()
                    .ok_or("owner workspace required")?;
                if workspace.owner_id != *owner_id
                    || !workspace.authenticate_owner(token)
                    || record.snapshot.persona_id != *persona_id
                    || record.snapshot.persona_version != *version
                {
                    return Err("private owner authority denied".into());
                }
                Ok((workspace, persona_id.clone(), RightsUse::PrivatePreview))
            }
        }
    }

    fn reserve(
        &self,
        service: &Rt1WorkspaceService,
        token: &str,
        scope: &VerifiedProviderScope<'_>,
        context: Option<(&str, &vpr_integration::ProviderDescriptor, &str)>,
    ) -> Result<(), String> {
        if let Self::Visitor(permit) = self {
            return service.admit_provider_with_context(
                token,
                permit,
                Some(scope),
                context,
                || Ok(()),
            );
        }
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(service.transaction)?;
        let mut record = required_persona()?;
        let now = server_now_millis()?;
        let (_, persona_id, usage) = self.authorize(&record, token, now)?;
        let version = record.snapshot.persona_version;
        let workspace = record
            .workspace
            .as_mut()
            .ok_or("owner workspace required")?;
        reserve_for_use(workspace, &persona_id, now, scope, usage)?;
        let (kind, provider, contract) = context.ok_or("RT1_PROVIDER_CONTEXT_REQUIRED")?;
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
        commit_current_record(&record)
    }
}

pub(super) struct OwnerProviderAccounting {
    pub(super) workspace: std::sync::Arc<Rt1WorkspaceService>,
    pub(super) bearer_token: String,
    pub(super) authority: AccountingAuthority,
    pub(super) pricing: std::sync::Arc<dyn VerifiedProviderPricing>,
}

impl std::fmt::Debug for OwnerProviderAccounting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OwnerProviderAccounting")
            .finish_non_exhaustive()
    }
}

struct OwnerProviderReservation {
    pub(super) workspace: std::sync::Arc<Rt1WorkspaceService>,
    owner_id: String,
    pub(super) bearer_token: String,
    pub(super) authority: AccountingAuthority,
    quote: VerifiedProviderQuote,
    operation_id: String,
    operation: vpr_runtime::ProviderOperation,
    provider: vpr_integration::ProviderDescriptor,
    pub(super) pricing: std::sync::Arc<dyn VerifiedProviderPricing>,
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
            && self
                .pricing
                .contract_evidence_ref(operation, provider)
                .is_none()
        {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        let operation_id = if operation == vpr_runtime::ProviderOperation::Avatar {
            let id = self
                .pricing
                .avatar_operation_id()
                .ok_or(RuntimeDenyReason::EgressDenied)?;
            if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(RuntimeDenyReason::EgressDenied);
            }
            id.to_owned()
        } else {
            let mut nonce = [0_u8; 16];
            getrandom::fill(&mut nonce).map_err(|_| RuntimeDenyReason::InternalError)?;
            format!("{:032x}", u128::from_be_bytes(nonce))
        };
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
        self.authority
            .reserve(&self.workspace, &self.bearer_token, &scope, context)
            .map_err(|_| RuntimeDenyReason::EgressDenied)?;
        Ok(Box::new(OwnerProviderReservation {
            workspace: std::sync::Arc::clone(&self.workspace),
            owner_id: self.authority.owner_id().to_owned(),
            bearer_token: self.bearer_token.clone(),
            authority: self.authority.clone(),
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

    fn bind_avatar_session(&self, session_id: &str) -> Result<(), vpr_runtime::RuntimeDenyReason> {
        if self.operation != vpr_runtime::ProviderOperation::Avatar {
            return Err(vpr_runtime::RuntimeDenyReason::EgressDenied);
        }
        self.workspace
            .bind_avatar_budget_session(&self.owner_id, &self.operation_id, session_id)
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
        let now = server_now_millis()?;
        let (workspace, persona_id, usage) =
            self.authority.authorize(&record, &self.bearer_token, now)?;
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
        require_representation_rights_for_use(workspace, &persona_id, now, &scope, usage)?;
        workspace
            .session_budget
            .as_ref()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .require_continuable(&self.operation_id)
            .map_err(|_| "RT1_BUDGET_RESERVATION_DENIED".into())
    }
}
