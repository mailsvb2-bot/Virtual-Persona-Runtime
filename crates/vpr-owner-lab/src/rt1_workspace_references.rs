//! Reference commands share the canonical owner transaction and record.
use super::{Rt1WorkspaceService, authenticated_owner_workspace_mut, required_persona};
use crate::persona_persistence::commit_current_record;
use crate::{ReferenceKind, ReferenceSummary, persona_transaction};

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
        workspace.preparation.require_resolved(kind)?;
        let summary = workspace
            .references
            .replace(persona, version, kind, media_type, payload)?;
        workspace.preparation.invalidate(kind);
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
        workspace.preparation.require_resolved(kind)?;
        workspace.references.clear(kind);
        workspace.preparation.invalidate(kind);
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
