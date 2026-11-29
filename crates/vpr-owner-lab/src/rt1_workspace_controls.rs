//! Owner controls using the existing canonical workspace transaction.
use super::{Rt1WorkspaceService, authenticated_owner_workspace_mut, required_persona};
use crate::persona_persistence::commit_current_record;
use crate::persona_transaction;
use crate::rt1_visitor_session_manager::{PendingVisitorRevocations, VisitorSessionManager};

impl Rt1WorkspaceService {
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
    ) -> Result<(), String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, version) = authenticated_owner_workspace_mut(&mut record, owner_token)?;
        if version != expected_persona_version {
            return Err("STALE_PERSONA_VERSION".into());
        }
        match &mut workspace.session_budget {
            Some(budget) => budget
                .set_limit(limit)
                .map_err(|_| "RT1_BUDGET_LIMIT_BELOW_USAGE")?,
            None => {
                workspace.session_budget =
                    Some(vpr_policy::session_budget::SessionBudget::new(limit));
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
}


/// Deny configured operations until trusted per-operation representation and
/// cost inputs are available. An owner-selected budget is not a provider tariff.
pub(super) fn require_verified_provider_scope(
    workspace: &crate::rt1_workspace::OwnerWorkspaceRecord,
) -> Result<(), String> {
    if workspace.representation_rights.is_empty() {
        return Err("RT1_REPRESENTATION_RIGHTS_REQUIRED".into());
    }
    if workspace.session_budget.is_none() {
        return Err("RT1_BUDGET_REQUIRED".into());
    }
    Err("RT1_PROVIDER_COST_AND_REPRESENTATION_UNVERIFIED".into())
}
