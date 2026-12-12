//! Reference commands share the canonical owner transaction and record.
use super::{Rt1WorkspaceService, authenticated_owner_workspace_mut, required_persona};
use crate::persona_persistence::commit_current_record;
use crate::{ReferenceKind, ReferenceSummary, persona_transaction};
use vpr_policy::representation_rights::{RepresentationKind, RightsRequest, RightsUse};

impl Rt1WorkspaceService {
    /// Returns only reference metadata for the authenticated owner.
    ///
    /// # Errors
    /// Denies invalid credentials or unavailable canonical state.
    pub fn reference_status(&self, token: &str) -> Result<Vec<ReferenceSummary>, String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, _) = authenticated_owner_workspace_mut(&mut record, token)?;
        Ok(workspace.references.summaries())
    }

    /// Retains a reference only on the existing encrypted Linux store.
    ///
    /// # Errors
    /// Denies missing protection, stale versions, credentials or unsupported media.
    pub fn retain_reference(
        &self,
        token: &str,
        version: u64,
        kind: ReferenceKind,
        media_type: String,
        payload: Vec<u8>,
    ) -> Result<ReferenceSummary, String> {
        if !protected_reference_store() {
            return Err("protected reference storage unavailable".into());
        }
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, persona, current) = authenticated_owner_workspace_mut(&mut record, token)?;
        if version != current {
            return Err("stale Persona version".into());
        }
        workspace.require_private_preparation()?;
        let summary = workspace
            .references
            .replace(persona, version, kind, media_type, payload)?;
        workspace.preparation.invalidate(kind)?;
        commit_current_record(&record)?;
        Ok(summary)
    }

    /// Erases just the selected reference through the canonical transaction.
    ///
    /// # Errors
    /// Denies invalid credentials, stale version or storage failures.
    pub fn erase_reference(
        &self,
        token: &str,
        version: u64,
        kind: ReferenceKind,
    ) -> Result<(), String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, _, current) = authenticated_owner_workspace_mut(&mut record, token)?;
        if version != current {
            return Err("stale Persona version".into());
        }
        workspace.require_private_preparation()?;
        workspace.references.clear(kind);
        workspace.preparation.invalidate(kind)?;
        commit_current_record(&record)
    }
}

pub(super) fn protected_reference_store() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::persona_linux_crypto::configured()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

impl Rt1WorkspaceService {
    pub(crate) fn portrait_source(
        &self,
        token: &str,
        digest: &str,
    ) -> Result<(crate::PreparationStatus, Vec<u8>), String> {
        if !protected_reference_store() {
            return Err("private storage unavailable".into());
        }
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = required_persona()?;
        let (workspace, persona, version) = authenticated_owner_workspace_mut(&mut record, token)?;
        workspace.require_private_preparation()?;
        let status = workspace
            .preparation
            .statuses()
            .into_iter()
            .find(|s| {
                s.reference.kind == ReferenceKind::Appearance
                    && s.reference.sha256 == digest
                    && s.reference.persona_id == persona
                    && s.reference.persona_version == version
                    && !matches!(s.state.as_str(), "cancelled" | "failed")
            })
            .ok_or("portrait missing")?;
        let request = RightsRequest {
            owner_id: &workspace.owner_id,
            persona_id: &persona,
            representation_id: digest,
            kind: RepresentationKind::Face,
            usage: if status.preview_prepared() {
                RightsUse::PrivatePreview
            } else {
                RightsUse::Preparation
            },
            commercial: false,
            territory: None,
            now_millis: super::server_now_millis()?,
        };
        if !workspace
            .representation_rights
            .iter()
            .any(|grant| grant.authorize(&request).is_ok())
        {
            return Err("portrait rights denied".into());
        }
        let bytes = workspace
            .references
            .preparation_payload(&status.reference)?;
        Ok((status, bytes))
    }
}
