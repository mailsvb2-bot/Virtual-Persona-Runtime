//! Authenticated preparation commands inside the canonical workspace transaction.
use super::{Rt1WorkspaceService, authenticated_owner_workspace_mut, required_persona};
use crate::owner_context::ReviewedOwnerContext;
use crate::persona_persistence::commit_current_record;
use crate::{PreparationStatus, ReferenceKind, persona_transaction};
use std::fmt::Write as _;
use vpr_domain::PreparationJobId;

impl Rt1WorkspaceService {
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

    /// Persist the dispatch fence before handing work to a trusted executor.
    ///
    /// # Errors
    /// Rejects stale versions, stale jobs, repeated dispatch and invalid credentials.
    pub fn begin_preparation_dispatch(
        &self,
        token: &str,
        version: u64,
        kind: ReferenceKind,
        id: &str,
        binding: &vpr_integration::PreparationBinding,
    ) -> Result<PreparationStatus, String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, current) = authenticated_owner_workspace_mut(&mut record, token)?;
        if version != current {
            return Err("stale Persona version".into());
        }
        let status = workspace.preparation.begin_dispatch(kind, id, binding)?;
        commit_current_record(&record)?;
        Ok(status)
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
