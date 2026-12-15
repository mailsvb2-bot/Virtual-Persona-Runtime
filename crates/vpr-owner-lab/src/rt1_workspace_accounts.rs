//! Owner-isolated mutations inside the ONE existing canonical Persona envelope.
//! The multi-owner enrollment entry is deliberately internal: a public signup
//! must first bind a separately reviewed Persona and non-duplicated provider
//! engine. Never create a second account registry or independent file store.
use vpr_policy::publication_lifecycle::PublicationStatus;

use super::{Rt1WorkspaceService, WorkspaceStatus};
use crate::owner_context::{DurableReviewedOwnerContextSnapshot, ReviewedOwnerContext};
use crate::persona_persistence::{
    AdditionalOwnerPersona, PersistedPersonaV2, commit_current_record, load_current_record,
};
use crate::persona_transaction;
use crate::rt1_visitor_session_manager::VisitorSessionManager;
use crate::rt1_workspace::OwnerWorkspaceRecord;

pub(super) fn private_authority_in_record<'a>(
    record: &'a PersistedPersonaV2,
    token: &str,
) -> Result<
    (
        &'a OwnerWorkspaceRecord,
        &'a DurableReviewedOwnerContextSnapshot,
        bool,
    ),
    String,
> {
    if let Some(primary) = &record.workspace {
        if primary.authenticate_owner(token) {
            return Ok((primary, &record.snapshot, true));
        }
    }
    for entry in record.additional_owner_personas.values() {
        if entry.workspace.authenticate_owner(token) {
            return Ok((&entry.workspace, &entry.snapshot, false));
        }
    }
    Err("owner authorization denied".into())
}

fn status_for(record: &PersistedPersonaV2, owner_token: &str) -> Result<WorkspaceStatus, String> {
    let (workspace, snapshot, _) = private_authority_in_record(record, owner_token)?;
    Ok(workspace_status(
        workspace,
        &snapshot.persona_id,
        snapshot.persona_version,
    ))
}

fn workspace_status(
    workspace: &OwnerWorkspaceRecord,
    persona_id: &str,
    persona_version: u64,
) -> WorkspaceStatus {
    let publication_status = workspace.status().map(|status| match status {
        PublicationStatus::Private => "private",
        PublicationStatus::Published => "published",
        PublicationStatus::Paused => "paused",
        PublicationStatus::Unpublished => "unpublished",
    });
    let usage = workspace
        .session_budget
        .as_ref()
        .and_then(|budget| budget.usage().ok());
    let pending = workspace
        .session_budget
        .as_ref()
        .and_then(|budget| budget.pending_counts().ok());
    let (appearance_preparation_provider, appearance_preparation_configuration_status) =
        match crate::rt1_owner_provider_profile::profile_for_owner(&workspace.owner_id) {
            Ok(Some(profile)) => match profile.musetalk_preparation {
                Some(preparation) => (Some(preparation.model.provider()), "configured"),
                None => (None, "not_configured"),
            },
            Ok(None) => (None, "not_configured"),
            Err(_) => (None, "invalid"),
        };
    WorkspaceStatus {
        appearance_preparation_provider,
        appearance_preparation_configuration_status,
        owner_id: workspace.owner_id.clone(),
        persona_id: persona_id.to_owned(),
        persona_version,
        publication_status,
        representation_rights_count: workspace.representation_rights.len(),
        references: workspace.references.summaries(),
        preparation: workspace.preparation.statuses(),
        reference_storage_available: super::references::protected_reference_store(),
        budget_currency: workspace
            .session_budget
            .as_ref()
            .and_then(vpr_policy::session_budget::SessionBudget::currency),
        budget_confirmed_minor_units: usage.map(|(spent, _)| spent),
        budget_reserved_minor_units: usage.map(|(_, reserved)| reserved),
        budget_pending_unbound: pending.map(|(unbound, _, _)| unbound),
        budget_pending_stop: pending.map(|(_, stop, _)| stop),
        budget_pending_receipt: pending.map(|(_, _, receipt)| receipt),
        budget_remaining_minor_units: workspace
            .session_budget
            .as_ref()
            .and_then(|budget| budget.remaining().ok()),
    }
}

fn provision_in_record(
    record: &mut PersistedPersonaV2,
    snapshot: DurableReviewedOwnerContextSnapshot,
) -> Result<(String, String), String> {
    ReviewedOwnerContext::from_durable_snapshot(&snapshot)
        .map_err(|_| "additional reviewed Persona is invalid")?;
    if snapshot.persona_id == record.snapshot.persona_id
        || record
            .additional_owner_personas
            .values()
            .any(|p| p.snapshot.persona_id == snapshot.persona_id)
    {
        return Err("Persona identity already belongs to an owner".into());
    }
    let (workspace, owner_token) = OwnerWorkspaceRecord::provision()?;
    let owner_id = workspace.owner_id.clone();
    if record.additional_owner_personas.contains_key(&owner_id)
        || record
            .workspace
            .as_ref()
            .is_some_and(|primary| primary.owner_id == owner_id)
    {
        return Err("owner identity collision".into());
    }
    record.additional_owner_personas.insert(
        owner_id.clone(),
        AdditionalOwnerPersona {
            snapshot,
            workspace,
        },
    );
    record.clone().validate()?;
    Ok((owner_id, owner_token))
}

fn correction_in_record(
    record: &mut PersistedPersonaV2,
    owner_token: &str,
    next: DurableReviewedOwnerContextSnapshot,
) -> Result<String, String> {
    ReviewedOwnerContext::from_durable_snapshot(&next)
        .map_err(|_| "reviewed Persona correction invalid")?;
    let (owner_id, owned) = record
        .additional_owner_personas
        .iter_mut()
        .find(|(_, owned)| owned.workspace.authenticate_owner(owner_token))
        .ok_or("owner authorization denied")?;
    if owned.snapshot.persona_id != next.persona_id
        || owned.snapshot.persona_version.checked_add(1) != Some(next.persona_version)
    {
        return Err("cross-owner or nonmonotonic Persona correction denied".into());
    }
    owned
        .workspace
        .on_persona_correction(next.persona_version)?;
    owned.snapshot = next;
    let owner_id = owner_id.clone();
    record.clone().validate()?;
    Ok(owner_id)
}

impl Rt1WorkspaceService {
    /// Bind the exact visitor bearer to its owner and reviewed Persona before
    /// choosing a credential profile or allocating a provider/worker session.
    ///
    /// # Errors
    /// Rejects invalid or revoked visitor credentials and invalid canonical state.
    pub fn owner_binding_for_visitor(
        &self,
        bearer_token: &str,
    ) -> Result<super::VisitorOwnerBinding, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _tx = persona_transaction::begin_workspace(self.transaction)?;
        let record = super::required_persona()?;
        let permit =
            super::admit_visitor_in_record(&record, bearer_token, super::server_now_millis()?)?;
        let (_, persona_id, persona_version) =
            super::published_visitor_workspace(&record, &permit)?;
        Ok(super::VisitorOwnerBinding {
            owner_id: permit.owner_id().to_owned(),
            persona_id: persona_id.to_owned(),
            persona_version,
            is_primary: record
                .workspace
                .as_ref()
                .is_some_and(|primary| primary.owner_id == permit.owner_id()),
        })
    }

    /// Authenticate the primary local owner independently of publication.
    /// # Errors
    /// Denies non-primary credentials or unavailable canonical storage.
    pub fn private_owner_binding(
        &self,
        owner_token: &str,
    ) -> Result<super::VisitorOwnerBinding, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _tx = persona_transaction::begin_workspace(self.transaction)?;
        let record = super::required_persona()?;
        let workspace = record
            .workspace
            .as_ref()
            .ok_or("owner workspace required")?;
        if !workspace.authenticate_owner(owner_token) {
            return Err("owner authorization denied".into());
        }
        Ok(super::VisitorOwnerBinding {
            owner_id: workspace.owner_id.clone(),
            persona_id: record.snapshot.persona_id,
            persona_version: record.snapshot.persona_version,
            is_primary: true,
        })
    }

    /// Resolve authenticated private accounting identity for any canonical owner.
    /// Legacy primary-only preview bindings remain unchanged.
    pub(super) fn private_accounting_binding(
        &self,
        owner_token: &str,
    ) -> Result<super::VisitorOwnerBinding, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _tx = persona_transaction::begin_workspace(self.transaction)?;
        let record = super::required_persona()?;
        let (workspace, snapshot, is_primary) = private_authority_in_record(&record, owner_token)?;
        Ok(super::VisitorOwnerBinding {
            owner_id: workspace.owner_id.clone(),
            persona_id: snapshot.persona_id.clone(),
            persona_version: snapshot.persona_version,
            is_primary,
        })
    }

    /// Existing single-owner route now understands exactly authenticated
    /// additional owners, without treating browser identity as authority.
    pub(super) fn status_for_authenticated_owner(
        &self,
        owner_token: &str,
    ) -> Result<WorkspaceStatus, String> {
        let _tx = persona_transaction::begin_workspace(self.transaction)?;
        let record = load_current_record()?.ok_or("reviewed Persona missing")?;
        status_for(&record, owner_token)
    }

    /// Provision a second owner only from a separately reviewed canonical
    /// snapshot. No external route is permitted until private Persona capture
    /// and per-owner engine selection are fully wired.
    pub(crate) fn provision_verified_additional_owner(
        &self,
        reviewed: DurableReviewedOwnerContextSnapshot,
    ) -> Result<(String, String), String> {
        let _tx = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = load_current_record()?.ok_or("reviewed Persona missing")?;
        let credentials = provision_in_record(&mut record, reviewed)?;
        commit_current_record(&record)?;
        Ok(credentials)
    }

    pub(crate) fn additional_owner_claims(
        &self,
        owner_token: &str,
    ) -> Result<crate::ReviewedOwnerContextSnapshot, String> {
        let _tx = persona_transaction::begin_workspace(self.transaction)?;
        let record = super::required_persona()?;
        let owned = record
            .additional_owner_personas
            .values()
            .find(|entry| entry.workspace.authenticate_owner(owner_token))
            .ok_or("additional owner authorization denied")?;
        let context = ReviewedOwnerContext::from_durable_snapshot(&owned.snapshot)
            .map_err(|_| "reviewed Persona invalid")?;
        Ok(context.snapshot())
    }

    pub(crate) fn correct_additional_owner_claim(
        &self,
        owner_token: &str,
        expected_version: u64,
        id: &vpr_domain::ClaimId,
        statement: String,
        kind: vpr_domain::ClaimKind,
        visitors: &VisitorSessionManager,
    ) -> Result<(), String> {
        let snapshot = {
            let _tx = persona_transaction::begin_workspace(self.transaction)?;
            let record = super::required_persona()?;
            let owned = record
                .additional_owner_personas
                .values()
                .find(|entry| entry.workspace.authenticate_owner(owner_token))
                .ok_or("additional owner authorization denied")?;
            if owned.snapshot.persona_version != expected_version {
                return Err("STALE_PERSONA_VERSION".into());
            }
            owned.snapshot.clone()
        };
        let mut context = ReviewedOwnerContext::from_durable_snapshot(&snapshot)
            .map_err(|_| "reviewed Persona invalid")?;
        context
            .correct_claim_with_persistence(id, statement, kind, |next| {
                self.correct_verified_additional_owner(owner_token, next.clone(), visitors)
            })
            .map_err(|_| "owner claim correction denied".into())
    }

    pub(crate) fn add_additional_owner_claim(
        &self,
        owner_token: &str,
        expected_version: u64,
        statement: String,
        kind: vpr_domain::ClaimKind,
        visitors: &VisitorSessionManager,
    ) -> Result<(), String> {
        let snapshot = {
            let _tx = persona_transaction::begin_workspace(self.transaction)?;
            let record = super::required_persona()?;
            let owned = record
                .additional_owner_personas
                .values()
                .find(|entry| entry.workspace.authenticate_owner(owner_token))
                .ok_or("additional owner authorization denied")?;
            if owned.snapshot.persona_version != expected_version {
                return Err("STALE_PERSONA_VERSION".into());
            }
            owned.snapshot.clone()
        };
        // Bounded context; the client cannot overwrite reserved behavior IDs.
        if snapshot.claims.len() >= 128 {
            return Err("RT1_OWNER_CLAIM_CAPACITY".into());
        }
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| "claim entropy unavailable")?;
        let suffix: String = bytes
            .iter()
            .fold(String::with_capacity(32), |mut out, byte| {
                use std::fmt::Write as _;
                let _ = write!(out, "{byte:02x}");
                out
            });
        let id = vpr_domain::ClaimId::new(format!("owner-material-{suffix}"))
            .map_err(|_| "claim identity unavailable")?;
        let mut context = ReviewedOwnerContext::from_durable_snapshot(&snapshot)
            .map_err(|_| "reviewed Persona invalid")?;
        context
            .add_claim_with_persistence(id, statement, kind, |next| {
                self.correct_verified_additional_owner(owner_token, next.clone(), visitors)
            })
            .map_err(|_| "owner claim addition denied".into())
    }

    pub(crate) fn change_additional_owner_claim_visibility(
        &self,
        owner_token: &str,
        expected_version: u64,
        id: &vpr_domain::ClaimId,
        delete: bool,
        visitors: &VisitorSessionManager,
    ) -> Result<(), String> {
        let snapshot = {
            let _tx = persona_transaction::begin_workspace(self.transaction)?;
            let record = super::required_persona()?;
            let owned = record
                .additional_owner_personas
                .values()
                .find(|entry| entry.workspace.authenticate_owner(owner_token))
                .ok_or("additional owner authorization denied")?;
            if owned.snapshot.persona_version != expected_version {
                return Err("STALE_PERSONA_VERSION".into());
            }
            owned.snapshot.clone()
        };
        let mut context = ReviewedOwnerContext::from_durable_snapshot(&snapshot)
            .map_err(|_| "reviewed Persona invalid")?;
        context
            .change_claim_visibility(id, delete, |next| {
                self.correct_verified_additional_owner(owner_token, next.clone(), visitors)
            })
            .map_err(|_| "owner claim visibility change denied".into())
    }

    /// A correction may mutate ONLY the authenticated owner's own Persona.
    /// Commit first, invalidate exact-owner permits under the transaction,
    /// then perform potentially blocking remote STOP after releasing the lock.
    #[allow(dead_code)]
    pub(crate) fn correct_verified_additional_owner(
        &self,
        owner_token: &str,
        reviewed: DurableReviewedOwnerContextSnapshot,
        visitors: &VisitorSessionManager,
    ) -> Result<(), String> {
        let pending = {
            let _tx = persona_transaction::begin_workspace(self.transaction)?;
            let mut record = load_current_record()?.ok_or("reviewed Persona missing")?;
            let owner_id = correction_in_record(&mut record, owner_token, reviewed)?;
            commit_current_record(&record)?;
            visitors.take_for_revocation_for_owner(&owner_id)
        };
        pending.revoke();
        Ok(())
    }
}

#[cfg(all(test, not(windows)))]
#[path = "rt1_workspace_accounts_tests.rs"]
mod tests;
