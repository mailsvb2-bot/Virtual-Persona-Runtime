//! Authenticated preparation commands inside the canonical workspace transaction.
use super::controls::{
    VerifiedProviderScope, bind_verified_provider_context, require_verified_provider_scope,
};
use super::{Rt1WorkspaceService, authenticated_owner_workspace_mut, required_persona};
use crate::owner_context::ReviewedOwnerContext;
use crate::persona_persistence::commit_current_record;
use crate::providers::scoped_preparation_provider;
use crate::{PreparationStatus, ReferenceKind, persona_transaction};
use std::fmt::Write as _;
use vpr_domain::PreparationJobId;
use vpr_integration::{
    PreparationBinding, PreparationInput, PreparationObservation, PreparationOperation,
    PreparationPort, ProviderDescriptor,
};
use vpr_policy::representation_rights::{RepresentationKind, RightsUse};
use vpr_policy::{ConsentState, DataClass, EgressDecision, EgressRequest, decide_egress};

/// Trusted server-verified preparation terms, never accepted directly from HTTP.
pub struct PreparationAdmission {
    pub binding: PreparationBinding,
    pub provider: ProviderDescriptor,
    pub consent: ConsentState,
    pub provider_policy_allows: bool,
    pub local_only_required: bool,
    pub maximum_charge: u64,
    pub currency: vpr_policy::tariffs::Currency,
    pub contract_evidence_ref: String,
}

struct PreparationCancellation<'a> {
    workspace: &'a Rt1WorkspaceService,
    token: &'a str,
    admission: &'a PreparationAdmission,
}

impl vpr_integration::CancellationProbe for PreparationCancellation<'_> {
    fn is_cancelled(&self) -> bool {
        self.workspace
            .check_preparation_dispatch(self.token, self.admission)
            .is_err()
    }

    fn accounting_operation_id(&self) -> Option<&str> {
        Some(self.admission.binding.job_id.as_str())
    }
}

fn reference_kind(binding: &PreparationBinding) -> Result<ReferenceKind, String> {
    match binding.modality {
        vpr_domain::Modality::Voice => Ok(ReferenceKind::Voice),
        vpr_domain::Modality::Video => Ok(ReferenceKind::Appearance),
        vpr_domain::Modality::Text => Err("invalid preparation modality".into()),
    }
}

fn require_preparation_policy(admission: &PreparationAdmission) -> Result<(), String> {
    if !matches!(
        decide_egress(EgressRequest {
            data_class: DataClass::Biometric,
            provider_policy_allows: admission.provider_policy_allows,
            consent: admission.consent,
            local_only_required: admission.local_only_required,
        }),
        EgressDecision::Allow(_)
    ) || admission.maximum_charge == 0
        || admission.contract_evidence_ref.trim().is_empty()
        || admission.binding.configuration_sha256 == [0; 32]
    {
        return Err("RT1_PREPARATION_ADMISSION_DENIED".into());
    }
    Ok(())
}

impl Rt1WorkspaceService {
    /// Recover scoped provider operations without a new biometric upload.
    pub(super) fn recover_scoped_preparation(
        &self,
        owner: &str,
        operation: &str,
    ) -> Result<bool, String> {
        let status = {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            let record = required_persona()?;
            let workspace = record
                .workspace
                .iter()
                .chain(
                    record
                        .additional_owner_personas
                        .values()
                        .map(|entry| &entry.workspace),
                )
                .find(|workspace| workspace.owner_id == owner)
                .ok_or("preparation owner missing")?;
            workspace
                .session_budget
                .as_ref()
                .ok_or("RT1_BUDGET_REQUIRED")?
                .require_recoverable_hold(operation)
                .map_err(|_| "preparation reserve unavailable")?;
            workspace
                .preparation
                .find(operation)
                .ok_or("preparation missing")?
        };
        if !status.dispatch_unresolved {
            return Ok(true);
        }
        let provider =
            scoped_preparation_provider(owner, status.reference.kind, &status.reference.sha256)?;
        if status.configuration_sha256 != Some(provider.configuration) {
            return Ok(false);
        }
        let observation =
            self.reconcile_preparation_for_owner(owner, &status, provider.port.as_ref())?;
        let local_operation_prefix = match provider.descriptor.provider.as_str() {
            "minimax-h3-comfyui" => Some("h3"),
            "metrotrance-qwen" | "metrotrance-chatterbox" => Some("local-voice"),
            _ => None,
        };
        if let Some(prefix) = local_operation_prefix
            && let PreparationObservation::Created { resource_id } = &observation
        {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            let mut record = required_persona()?;
            let workspace = record
                .workspace
                .iter_mut()
                .chain(
                    record
                        .additional_owner_personas
                        .values_mut()
                        .map(|entry| &mut entry.workspace),
                )
                .find(|w| w.owner_id == owner)
                .ok_or("portrait owner changed")?;
            let operation = PreparationOperation {
                binding: status.binding(provider.configuration)?,
                external_id: format!("{prefix}:{}", status.job_id),
            };
            // Cancellation or reference replacement may have won the race
            // while the provider observation was outside the transaction.
            // Retain its dispatch fence for the next cleanup reconciliation.
            if workspace
                .preparation
                .find(operation.binding.job_id.as_str())
                .is_none_or(|current| current.state != "validating")
            {
                return Ok(false);
            }
            workspace
                .preparation
                .confirm_local_preview(&operation, resource_id)?;
            commit_current_record(&record)?;
            return Ok(true);
        }
        // Resource existence is not terminal: cancellation or quality
        // rejection may still require provider cleanup under this hold.
        Ok(matches!(
            observation,
            PreparationObservation::Cancelled | PreparationObservation::Failed
        ))
    }

    /// Build the exact server-side binding for a queued reference.
    ///
    /// # Errors
    /// Denies stale jobs, references or missing scoped credentials.
    pub fn scoped_preparation_binding(
        &self,
        token: &str,
        version: u64,
        job_id: &str,
        digest: &str,
    ) -> Result<(PreparationBinding, ProviderDescriptor), String> {
        let owner = self.owner_status(token)?;
        if owner.persona_version != version {
            return Err("stale Persona version".into());
        }
        let status = owner
            .preparation
            .iter()
            .find(|status| {
                status.job_id == job_id
                    && status.state == "queued"
                    && status.reference.sha256 == digest
            })
            .ok_or("queued reference missing")?;
        let provider = scoped_preparation_provider(
            &owner.owner_id,
            status.reference.kind,
            &status.reference.sha256,
        )?;
        Ok((status.binding(provider.configuration)?, provider.descriptor))
    }

    /// Execute through the authenticated owner's selected preparation adapter.
    ///
    /// # Errors
    /// Denies absent capabilities, changed configuration, rights or budget.
    pub fn execute_scoped_preparation(
        &self,
        token: &str,
        admission: &PreparationAdmission,
    ) -> Result<PreparationOperation, String> {
        let owner = self.owner_status(token)?.owner_id;
        let digest = admission
            .provider
            .representation
            .as_deref()
            .ok_or("preparation representation missing")?;
        let provider =
            scoped_preparation_provider(&owner, reference_kind(&admission.binding)?, digest)?;
        if admission.provider != provider.descriptor
            || admission.binding.configuration_sha256 != provider.configuration
        {
            return Err("preparation provider configuration mismatch".into());
        }
        let operation = self.execute_preparation(token, admission, provider.port.as_ref())?;
        // Obtain the first observation now. An ambiguous observation retains the
        // durable operation and reserve for normal recovery, never a new CREATE.
        self.recover_scoped_preparation(&owner, operation.binding.job_id.as_str())?;
        Ok(operation)
    }

    /// Queue a private attempt for an exact retained reference.
    ///
    /// # Errors
    /// Rejects stale versions, missing protection, active jobs and invalid credentials.
    pub fn queue_preparation(
        &self,
        token: &str,
        version: u64,
        kind: ReferenceKind,
    ) -> Result<PreparationStatus, String> {
        if !super::references::protected_reference_store() {
            return Err("protected reference storage unavailable".into());
        }
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, persona, current) = authenticated_owner_workspace_mut(&mut record, token)?;
        if version != current {
            return Err("stale Persona version".into());
        }
        workspace.require_private_preparation()?;
        let owner = workspace.owner_id.clone();
        let snapshot = if let Some(additional) = record.additional_owner_personas.get(&owner) {
            &additional.snapshot
        } else {
            &record.snapshot
        };
        let profile = ReviewedOwnerContext::from_durable_snapshot(snapshot)
            .map_err(|_| "invalid reviewed Persona")?;
        let (workspace, _, _) = authenticated_owner_workspace_mut(&mut record, token)?;
        let reference = workspace
            .references
            .summary(kind)
            .ok_or("reference missing")?
            .clone();
        if reference.persona_id != persona || reference.persona_version != version {
            return Err("stale reference".into());
        }
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|_| "preparation ID unavailable")?;
        let mut id = String::new();
        for byte in random {
            write!(&mut id, "{byte:02x}").expect("writing to String cannot fail");
        }
        let id = PreparationJobId::new(id).map_err(|e| e.to_string())?;
        let status = workspace
            .preparation
            .queue(reference, profile.profile(), id)?;
        commit_current_record(&record)?;
        Ok(status)
    }

    /// Execute an explicitly authorized attempt through the existing canonical
    /// owner transaction. Never retry CREATE after an ambiguous outcome.
    ///
    /// # Errors
    /// Denies absent rights, consent, funds, invalid credentials or provider failure.
    pub fn execute_preparation(
        &self,
        token: &str,
        admission: &PreparationAdmission,
        provider: &dyn PreparationPort,
    ) -> Result<PreparationOperation, String> {
        let (status, payload) = self.admit_preparation_dispatch(token, admission)?;
        let cancellation = PreparationCancellation {
            workspace: self,
            token,
            admission,
        };
        let input = PreparationInput {
            binding: &admission.binding,
            media_type: &status.reference.media_type,
            bytes: &payload,
        };
        // Any failure after the durable admission retains the full hold.
        self.check_preparation_dispatch(token, admission)?;
        let operation = provider
            .start(&input, &cancellation)
            .map_err(|_| "RT1_PREPARATION_OUTCOME_UNRESOLVED")?;
        if !operation.matches(&admission.binding) {
            return Err("foreign preparation operation".into());
        }
        self.bind_preparation_operation(token, &operation)?;
        Ok(operation)
    }

    fn admit_preparation_dispatch(
        &self,
        token: &str,
        admission: &PreparationAdmission,
    ) -> Result<(PreparationStatus, Vec<u8>), String> {
        require_preparation_policy(admission)?;
        crate::persona_store_lease::require_live_runtime_owner()?;
        if !super::references::protected_reference_store() {
            return Err("protected reference storage unavailable".into());
        }
        let kind = reference_kind(&admission.binding)?;
        let id = admission.binding.job_id.as_str();
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, persona, version) = authenticated_owner_workspace_mut(&mut record, token)?;
        if persona != admission.binding.persona_id.as_str()
            || version != admission.binding.persona_version.get()
        {
            return Err("stale preparation binding".into());
        }
        workspace.require_private_preparation()?;
        let status = workspace
            .preparation
            .begin_dispatch(kind, id, &admission.binding)?;
        let payload = workspace
            .references
            .preparation_payload(&status.reference)?;
        // A verified representation grant is scoped to the exact reference digest.
        let representation = status.reference.sha256.as_str();
        if admission.provider.representation.as_deref() != Some(representation) {
            return Err("preparation representation mismatch".into());
        }
        let (representation_kind, operation_kind) = match kind {
            ReferenceKind::Voice => (RepresentationKind::Voice, "voice_preparation"),
            ReferenceKind::Appearance => (RepresentationKind::Face, "appearance_preparation"),
        };
        let verified_grants = match std::env::var("VPR_RT1_VERIFIED_PRIVATE_GRANTS") {
            Ok(raw) => Some(raw),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err("invalid operator grants".into()),
        };
        super::references::import_private_grant(
            workspace,
            &status.reference,
            verified_grants.as_deref(),
            super::server_now_millis()?,
        )?;
        let representations = [(representation, representation_kind)];
        let scope = VerifiedProviderScope {
            operation: id,
            maximum_charge: admission.maximum_charge,
            currency: admission.currency,
            representations: &representations,
            commercial: false,
            territory: None,
        };
        require_verified_provider_scope(
            workspace,
            &persona,
            super::server_now_millis()?,
            Some(&scope),
            RightsUse::Preparation,
        )?;
        bind_verified_provider_context(
            workspace,
            &persona,
            version,
            &scope,
            (
                operation_kind,
                &admission.provider,
                &admission.contract_evidence_ref,
                false,
            ),
        )?;
        commit_current_record(&record)?;
        Ok((status, payload))
    }

    fn check_preparation_dispatch(
        &self,
        token: &str,
        admission: &PreparationAdmission,
    ) -> Result<(), String> {
        require_preparation_policy(admission)?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, persona, version) = authenticated_owner_workspace_mut(&mut record, token)?;
        let id = admission.binding.job_id.as_str();
        let status = workspace
            .preparation
            .statuses()
            .into_iter()
            .find(|status| status.job_id == id && status.state == "preparing")
            .ok_or("preparation no longer active")?;
        if persona != admission.binding.persona_id.as_str()
            || version != admission.binding.persona_version.get()
            || status.binding(admission.binding.configuration_sha256)? != admission.binding
            || status.configuration_sha256 != Some(admission.binding.configuration_sha256)
            || workspace.references.summary(status.reference.kind) != Some(&status.reference)
        {
            return Err("stale preparation binding".into());
        }
        let budget = workspace
            .session_budget
            .as_ref()
            .ok_or("RT1_BUDGET_REQUIRED")?;
        budget
            .require_outstanding(id)
            .map_err(|_| "preparation reserve unavailable")?;
        let context = budget
            .reservation_context(id)
            .ok_or("preparation context unavailable")?;
        if context.provider != admission.provider.provider
            || context.model != admission.provider.model
            || context.representation != admission.provider.representation
            || context.contract_evidence_ref != admission.contract_evidence_ref
        {
            return Err("preparation financial context changed".into());
        }
        let kind = match status.reference.kind {
            ReferenceKind::Voice => RepresentationKind::Voice,
            ReferenceKind::Appearance => RepresentationKind::Face,
        };
        let request = vpr_policy::representation_rights::RightsRequest {
            owner_id: &workspace.owner_id,
            persona_id: &persona,
            representation_id: &status.reference.sha256,
            kind,
            usage: RightsUse::Preparation,
            commercial: false,
            territory: None,
            now_millis: super::server_now_millis()?,
        };
        if !workspace
            .representation_rights
            .iter()
            .any(|grant| grant.authorize(&request).is_ok())
        {
            return Err("preparation rights revoked".into());
        }
        Ok(())
    }

    /// Persist the exact authenticated provider operation, including late
    /// CREATE responses after reference invalidation. No readiness is granted.
    ///
    /// # Errors
    /// Rejects foreign attempts, invalid credentials and conflicting operation IDs.
    pub fn bind_preparation_operation(
        &self,
        token: &str,
        operation: &vpr_integration::PreparationOperation,
    ) -> Result<(), String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, _) = authenticated_owner_workspace_mut(&mut record, token)?;
        workspace.preparation.bind_operation(operation)?;
        commit_current_record(&record)
    }

    /// Reconcile an existing attempt without sending the biometric reference again.
    /// The caller supplies the same trusted provider configuration as at admission.
    ///
    /// # Errors
    /// Denies mismatched configuration, missing holds or unverifiable operations.
    pub fn reconcile_preparation(
        &self,
        token: &str,
        binding: &PreparationBinding,
        provider: &dyn PreparationPort,
    ) -> Result<PreparationObservation, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let (status, owner) = {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            let mut record = required_persona()?;
            let (workspace, _, _) = authenticated_owner_workspace_mut(&mut record, token)?;
            let status = workspace
                .preparation
                .statuses()
                .into_iter()
                .find(|status| status.job_id == binding.job_id.as_str())
                .ok_or("preparation missing")?;
            if !status.dispatch_unresolved
                || status.configuration_sha256 != Some(binding.configuration_sha256)
                || status.binding(binding.configuration_sha256)? != *binding
            {
                return Err("preparation reconciliation binding denied".into());
            }
            workspace
                .session_budget
                .as_ref()
                .ok_or("RT1_BUDGET_REQUIRED")?
                .require_recoverable_hold(binding.job_id.as_str())
                .map_err(|_| "preparation reserve unavailable")?;
            (status, workspace.owner_id.clone())
        };
        self.reconcile_preparation_for_owner(&owner, &status, provider)
    }

    pub(super) fn reconcile_preparation_for_owner(
        &self,
        owner: &str,
        status: &PreparationStatus,
        provider: &dyn PreparationPort,
    ) -> Result<PreparationObservation, String> {
        let binding = status.binding(
            status
                .configuration_sha256
                .ok_or("preparation configuration missing")?,
        )?;
        let operation = if let Some(external_id) = &status.external_operation_id {
            PreparationOperation {
                binding: binding.clone(),
                external_id: external_id.clone(),
            }
        } else {
            let Some(operation) = provider
                .reconcile(&binding)
                .map_err(|_| "preparation lookup unresolved")?
            else {
                return Ok(PreparationObservation::Unknown);
            };
            operation
        };
        if !operation.matches(&binding) {
            return Err("foreign preparation operation".into());
        }
        // Persist the discovered identity before attempting external cleanup.
        self.record_preparation_observation(owner, &operation, &PreparationObservation::Unknown)?;
        let observation = if status.state == "cancelled" {
            provider.cancel(&operation)
        } else {
            provider.observe(&operation)
        }
        .map_err(|_| "preparation observation unresolved")?;
        self.record_preparation_observation(owner, &operation, &observation)?;
        Ok(observation)
    }

    fn record_preparation_observation(
        &self,
        owner: &str,
        operation: &PreparationOperation,
        observation: &PreparationObservation,
    ) -> Result<(), String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let workspace = record
            .workspace
            .iter_mut()
            .chain(
                record
                    .additional_owner_personas
                    .values_mut()
                    .map(|entry| &mut entry.workspace),
            )
            .find(|workspace| workspace.owner_id == owner)
            .ok_or("preparation owner missing")?;
        workspace
            .preparation
            .apply_observation(operation, observation)?;
        commit_current_record(&record)
    }

    /// Cancel only the exact attempt without claiming external STOP or refund.
    ///
    /// # Errors
    /// Rejects stale versions, stale jobs and invalid credentials.
    pub fn cancel_preparation(
        &self,
        token: &str,
        version: u64,
        kind: ReferenceKind,
        id: &str,
    ) -> Result<(), String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, current) = authenticated_owner_workspace_mut(&mut record, token)?;
        if version != current {
            return Err("stale Persona version".into());
        }
        workspace.preparation.cancel(kind, id)?;
        commit_current_record(&record)
    }
}
