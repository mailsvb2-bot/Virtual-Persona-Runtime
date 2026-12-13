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

fn executor_workspace<'a>(
    record: &'a crate::persona_persistence::PersistedPersonaV2,
    owner_id: &str,
    persona: &str,
    version: u64,
) -> Result<&'a super::OwnerWorkspaceRecord, String> {
    let (workspace, snapshot) = if let Some(primary) = record
        .workspace
        .as_ref()
        .filter(|workspace| workspace.owner_id == owner_id)
    {
        (primary, &record.snapshot)
    } else {
        let entry = record
            .additional_owner_personas
            .get(owner_id)
            .ok_or("preparation owner missing")?;
        (&entry.workspace, &entry.snapshot)
    };
    if workspace.owner_id != owner_id
        || snapshot.persona_id != persona
        || snapshot.persona_version != version
    {
        return Err("stale preparation owner identity".into());
    }
    Ok(workspace)
}

impl Rt1WorkspaceService {
    /// Resolve a current owner voice from the canonical record for adapter construction.
    /// The caller still owns all session, publication, rights and accounting gates.
    pub(crate) fn prepared_voice_for_executor(
        &self,
        owner_id: &str,
        persona: &str,
        version: u64,
    ) -> Result<Option<crate::PreparationStatus>, String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let record = required_persona()?;
        let workspace = executor_workspace(&record, owner_id, persona, version)?;
        let Some(reference) = workspace.references.summary(ReferenceKind::Voice) else {
            return Ok(None);
        };
        if reference.persona_id != persona || reference.persona_version != version {
            return Err("stale voice reference".into());
        }
        let status = workspace
            .preparation
            .statuses()
            .into_iter()
            .find(|status| &status.reference == reference && status.state == "validating")
            .ok_or("RT1_PERSONALIZED_VOICE_NOT_PREPARED")?;
        if !status.local_voice_prepared() && !status.external_voice_candidate() {
            return Err("RT1_PERSONALIZED_VOICE_NOT_RECONCILED".into());
        }
        workspace.require_private_preparation()?;
        let request = RightsRequest {
            owner_id,
            persona_id: &reference.persona_id,
            representation_id: &reference.sha256,
            kind: RepresentationKind::Voice,
            usage: RightsUse::PrivatePreview,
            commercial: false,
            territory: None,
            now_millis: super::server_now_millis()?,
        };
        if !workspace
            .representation_rights
            .iter()
            .any(|grant| grant.authorize(&request).is_ok())
        {
            return Err("private voice rights denied".into());
        }
        Ok(Some(status))
    }

    pub(crate) fn prepared_avatar_for_executor(
        &self,
        owner_id: &str,
        persona: &str,
        version: u64,
    ) -> Result<crate::PreparationStatus, String> {
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let record = required_persona()?;
        let workspace = executor_workspace(&record, owner_id, persona, version)?;
        workspace.require_private_preparation()?;
        let reference = workspace
            .references
            .summary(ReferenceKind::Appearance)
            .ok_or("appearance reference missing")?;
        if reference.persona_id != persona || reference.persona_version != version {
            return Err("stale appearance reference".into());
        }
        let status = workspace
            .preparation
            .statuses()
            .into_iter()
            .find(|status| &status.reference == reference && status.musetalk_candidate())
            .ok_or("RT1_PERSONALIZED_AVATAR_NOT_PREPARED")?;
        let request = RightsRequest {
            owner_id,
            persona_id: persona,
            representation_id: &reference.sha256,
            kind: RepresentationKind::Face,
            usage: RightsUse::PrivatePreview,
            commercial: false,
            territory: None,
            now_millis: super::server_now_millis()?,
        };
        if !workspace
            .representation_rights
            .iter()
            .any(|grant| grant.authorize(&request).is_ok())
        {
            return Err("private avatar rights denied".into());
        }
        Ok(status)
    }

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

// Import an independently verified, private grant once. The durable owner
// record remains authoritative: config reload must never undo a revocation.
pub(super) fn import_private_grant(
    workspace: &mut super::OwnerWorkspaceRecord,
    reference: &ReferenceSummary,
    raw: Option<&str>,
    now: u64,
) -> Result<(), String> {
    use vpr_policy::representation_rights::RepresentationGrant;
    let Some(raw) = raw else { return Ok(()) };
    let entries: Vec<RepresentationGrant> =
        serde_json::from_str(raw).map_err(|_| "invalid operator grants")?;
    let kind = match reference.kind {
        ReferenceKind::Voice => RepresentationKind::Voice,
        ReferenceKind::Appearance => RepresentationKind::Face,
    };
    let mut matching = entries.into_iter().filter(|g| {
        g.owner_id == workspace.owner_id
            && g.persona_id == reference.persona_id
            && g.representation_id == reference.sha256
            && g.kind == kind
    });
    let Some(grant) = matching.next() else {
        return Ok(());
    };
    if matching.next().is_some()
        || grant.commercial
        || grant.territories.is_some()
        || grant.uses.contains(&RightsUse::PublicInteraction)
        || grant.expires_at_millis.is_none()
    {
        return Err("invalid private representation scope".into());
    }
    grant
        .authorize(&RightsRequest {
            owner_id: &workspace.owner_id,
            persona_id: &reference.persona_id,
            representation_id: &reference.sha256,
            kind,
            usage: RightsUse::Preparation,
            commercial: false,
            territory: None,
            now_millis: now,
        })
        .map_err(|_| "private representation grant denied")?;
    for stored in &workspace.representation_rights {
        if stored.representation_id == reference.sha256 {
            if stored != &grant {
                return Err("conflicting or revoked private representation grant".into());
            }
            return Ok(());
        }
    }
    workspace.representation_rights.push(grant);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rt1_workspace::OwnerWorkspaceRecord;
    #[test]
    fn operator_import_is_scoped_private_idempotent_and_never_undoes_revocation() {
        let (mut owner, _) = OwnerWorkspaceRecord::provision().unwrap();
        let image = ReferenceSummary {
            kind: ReferenceKind::Appearance,
            persona_id: "p".into(),
            persona_version: 2,
            media_type: "image/png".into(),
            bytes: 256,
            sha256: "a".repeat(64),
        };
        let mut grant = serde_json::json!({"owner_id":owner.owner_id,"persona_id":"p","representation_id":image.sha256,
            "kind":"face","basis":"verified_self","evidence_ref":"fixture","uses":["preparation","private_preview"],
            "commercial":false,"territories":null,"expires_at_millis":100,"revoked":false});
        let data = serde_json::json!([grant]).to_string();
        let (mut other, _) = OwnerWorkspaceRecord::provision().unwrap();
        import_private_grant(&mut other, &image, Some(&data), 1).unwrap();
        assert!(other.representation_rights.is_empty());
        assert!(import_private_grant(&mut owner, &image, Some(&data), 100).is_err());
        let duplicate = serde_json::json!([grant, grant]).to_string();
        assert!(import_private_grant(&mut owner, &image, Some(&duplicate), 1).is_err());
        grant["uses"] = serde_json::json!(["preparation", "public_interaction"]);
        assert!(
            import_private_grant(
                &mut owner,
                &image,
                Some(&serde_json::json!([grant]).to_string()),
                1
            )
            .is_err()
        );
        for _ in 0..2 {
            import_private_grant(&mut owner, &image, Some(&data), 1).unwrap();
        }
        assert_eq!(owner.representation_rights.len(), 1);
        owner.representation_rights[0].revoked = true;
        assert!(import_private_grant(&mut owner, &image, Some(&data), 1).is_err());
        assert!(owner.representation_rights[0].revoked);
    }
}
