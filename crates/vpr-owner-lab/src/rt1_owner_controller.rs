//! Internal owner command boundary. Not exposed as HTTP until RT1 release entry.
use std::sync::{Arc, OnceLock};

use crate::rt1_owner_enrollment::Rt1OwnerEnrollments;
use crate::rt1_visitor_session_manager::VisitorSessionManager;
use crate::rt1_workspace_service::{Rt1WorkspaceService, WorkspaceStatus};

// In-process owner commands must never maintain separate visitor registries:
/// otherwise an owner pause through one controller would miss other sessions.
static OWNER_VISITOR_RUNTIME: OnceLock<(
    Arc<Rt1WorkspaceService>,
    Arc<VisitorSessionManager>,
    Arc<Rt1OwnerEnrollments>,
)> = OnceLock::new();

pub struct Rt1OwnerController {
    workspace: Arc<Rt1WorkspaceService>,
    visitors: Arc<VisitorSessionManager>,
    enrollments: Arc<Rt1OwnerEnrollments>,
}

impl Default for Rt1OwnerController {
    fn default() -> Self {
        Self::new()
    }
}

impl Rt1OwnerController {
    #[must_use]
    pub fn new() -> Self {
        let (workspace, visitors, enrollments) = OWNER_VISITOR_RUNTIME.get_or_init(|| {
            let workspace = Arc::new(Rt1WorkspaceService::new());
            let visitors = Arc::new(VisitorSessionManager::new(Arc::clone(&workspace)));
            (
                workspace,
                visitors,
                Arc::new(Rt1OwnerEnrollments::default()),
            )
        });
        Self {
            workspace: Arc::clone(workspace),
            visitors: Arc::clone(visitors),
            enrollments: Arc::clone(enrollments),
        }
    }

    /// Bind trusted pricing to the existing owner workspace before visitor startup.
    ///
    /// # Errors
    /// Denies invalid visitor authority or an engine that already started.
    pub fn bind_visitor_accounting(
        &self,
        engine: &mut crate::OwnerLabEngine,
        visitor_token: &str,
        pricing: Arc<dyn crate::VerifiedProviderPricing>,
    ) -> Result<(), String> {
        let accounting = self
            .workspace
            .provider_accounting(visitor_token.to_owned(), pricing)?;
        engine
            .bind_provider_accounting(accounting)
            .map_err(|error| error.code().to_owned())
    }

    /// Determine whether the authenticated visitor requires accounted dispatch.
    ///
    /// # Errors
    /// Denies invalid or stale visitor authority.
    pub fn visitor_requires_accounting(&self, token: &str) -> Result<bool, String> {
        self.workspace.visitor_requires_accounting(token)
    }

    /// Read the reviewed Persona identity from the SAME durable workspace
    /// used to admit and revoke visitor sessions.
    ///
    /// # Errors
    /// Denies missing reviewed Persona or invalid durable workspace state.
    pub fn current_persona_identity(&self) -> Result<(String, u64), String> {
        self.workspace.current_persona_identity()
    }

    /// Identify the exact owner and reviewed Persona from a server-issued
    /// visitor bearer, before selecting any external provider credentials.
    ///
    /// # Errors
    /// Rejects invalid, stale or revoked visitor authority.
    pub fn owner_binding_for_visitor(
        &self,
        bearer_token: &str,
    ) -> Result<crate::VisitorOwnerBinding, String> {
        self.workspace.owner_binding_for_visitor(bearer_token)
    }

    /// The legacy provider stack is not yet tenant-scoped.
    ///
    /// # Errors
    /// Rejects unknown, revoked, or non-primary visitor publication authority.
    pub fn require_legacy_provider_owner(&self, visitor_token: &str) -> Result<(), String> {
        self.workspace.require_legacy_provider_owner(visitor_token)
    }

    /// Return an exact canonical owner and private provider profile only
    /// after authenticating the visitor against the active publication.
    ///
    /// # Errors
    /// Denies revoked visitors, missing owner profiles and invalid credentials.
    pub fn owner_provider_binding_for_visitor(
        &self,
        visitor_token: &str,
    ) -> Result<
        (
            crate::VisitorOwnerBinding,
            Option<crate::OwnerProviderProfile>,
        ),
        String,
    > {
        let owner = self.workspace.owner_binding_for_visitor(visitor_token)?;
        let scoped =
            self.executor_profile(&owner.owner_id, &owner.persona_id, owner.persona_version)?;
        Ok((owner, scoped))
    }

    /// Authenticate the owner before opening its private provider profile.
    ///
    /// # Errors
    /// Denies invalid owner tokens or unavailable private profiles.
    pub fn owner_provider_binding_for_owner(
        &self,
        owner_token: &str,
    ) -> Result<(WorkspaceStatus, Option<crate::OwnerProviderProfile>), String> {
        let owner = self.workspace.owner_status(owner_token)?;
        let scoped =
            self.executor_profile(&owner.owner_id, &owner.persona_id, owner.persona_version)?;
        if let Some(reference) = owner
            .references
            .iter()
            .find(|reference| reference.kind == crate::ReferenceKind::Appearance)
        {
            let profile = scoped.as_ref().ok_or("RT1_PERSONALIZED_PROFILE_REQUIRED")?;
            if profile.worker_reference_sha256.as_deref() != Some(reference.sha256.as_str())
                || profile.worker_avatar_sha256.is_none()
            {
                return Err("RT1_PERSONALIZED_AVATAR_BINDING_REQUIRED".into());
            }
            if let Some(preparation) = &profile.musetalk_preparation {
                let candidate = self.workspace.prepared_avatar_for_executor(
                    &owner.owner_id,
                    &owner.persona_id,
                    owner.persona_version,
                )?;
                let configuration = crate::providers::musetalk_preparation::configuration(
                    &owner.owner_id,
                    preparation,
                    &reference.sha256,
                )?;
                if candidate.configuration_sha256 != Some(configuration)
                    || candidate.resource_id != profile.worker_avatar_sha256
                {
                    return Err("RT1_PERSONALIZED_AVATAR_CANDIDATE_MISMATCH".into());
                }
            }
        }
        Ok((owner, scoped))
    }

    fn executor_profile(
        &self,
        owner_id: &str,
        persona: &str,
        version: u64,
    ) -> Result<Option<crate::OwnerProviderProfile>, String> {
        let mut scoped = crate::rt1_owner_provider_profile::profile_for_owner(owner_id)?;
        if let Some(status) = self
            .workspace
            .prepared_voice_for_executor(owner_id, persona, version)?
        {
            let profile = scoped.as_mut().ok_or("RT1_PERSONALIZED_PROFILE_REQUIRED")?;
            let credential = profile
                .profile
                .tts
                .as_ref()
                .ok_or("OWNER_TTS_NOT_CONFIGURED")?;
            profile.profile.tts = Some(crate::providers::bind_prepared_voice(
                owner_id, credential, &status,
            )?);
        }
        Ok(scoped)
    }

    /// Start a private, bounded owner interview. The bearer is random and
    /// does not grant owner/publication authority before review and commit.
    ///
    /// # Errors
    /// Rejects invalid Persona names, resource exhaustion and entropy failures.
    pub fn begin_owner_registration(
        &self,
        persona_id: String,
    ) -> Result<(String, crate::OwnerCaptureSnapshot), String> {
        self.enrollments.begin(persona_id)
    }

    /// Start the existing enrollment with optional detailed behavioral capture.
    ///
    /// # Errors
    /// Rejects invalid Persona names, capacity and entropy failures.
    pub fn begin_owner_registration_with_behavior(
        &self,
        persona_id: String,
        detailed: bool,
    ) -> Result<(String, crate::OwnerCaptureSnapshot), String> {
        self.enrollments
            .begin_with_behavior_profile(persona_id, detailed)
    }

    /// # Errors
    /// Denies invalid or expired enrollment credentials.
    pub fn owner_registration_status(
        &self,
        token: &str,
    ) -> Result<crate::OwnerCaptureSnapshot, String> {
        self.enrollments.snapshot(token)
    }

    /// # Errors
    /// Denies unauthenticated or out-of-order interview answers.
    pub fn owner_registration_answer(
        &self,
        token: &str,
        expected_question_claim_id: &str,
        expected_answered_count: usize,
        answer: String,
    ) -> Result<crate::OwnerCaptureSnapshot, String> {
        self.enrollments.answer(
            token,
            expected_question_claim_id,
            expected_answered_count,
            answer,
        )
    }

    /// # Errors
    /// Rejects incomplete owner interviews.
    pub fn owner_registration_finish(
        &self,
        token: &str,
    ) -> Result<crate::OwnerCaptureSnapshot, String> {
        self.enrollments.finish(token)
    }

    /// # Errors
    /// Rejects unreviewed or unknown captured claims.
    pub fn owner_registration_approve(
        &self,
        token: &str,
        claim_id: &str,
    ) -> Result<crate::OwnerCaptureSnapshot, String> {
        self.enrollments.approve(token, claim_id)
    }

    /// Commit a new owner and reviewed Persona in the ONLY canonical store.
    ///
    /// # Errors
    /// Rejects incomplete reviews, duplicate Persona, unavailable storage,
    /// or invalid enrollment credentials.
    pub fn complete_owner_registration(&self, token: &str) -> Result<(String, String), String> {
        self.enrollments.complete(token, &self.workspace)
    }

    /// Share the exact in-process visitor registry with the eventual runtime.
    /// All owner revoke and visitor admission calls must use this same instance.
    #[must_use]
    pub fn visitor_sessions(&self) -> Arc<VisitorSessionManager> {
        Arc::clone(&self.visitors)
    }

    /// # Errors
    /// Refuses duplicate provisioning or unavailable canonical storage.
    pub fn provision_owner(&self) -> Result<(String, String), String> {
        self.workspace.provision_owner()
    }

    /// # Errors
    /// Denies invalid owner credentials or missing workspace.
    pub fn status(&self, owner_token: &str) -> Result<WorkspaceStatus, String> {
        self.workspace.owner_status(owner_token)
    }

    /// Queue a private preparation attempt through the canonical owner workspace.
    /// # Errors
    /// Denies stale versions, missing references or invalid owner credentials.
    pub fn queue_preparation(
        &self,
        token: &str,
        version: u64,
        kind: crate::ReferenceKind,
    ) -> Result<crate::PreparationStatus, String> {
        self.workspace.queue_preparation(token, version, kind)
    }

    /// Cancel the exact attempt without claiming remote STOP or refund.
    /// # Errors
    /// Denies stale attempts or invalid owner credentials.
    pub fn cancel_preparation(
        &self,
        token: &str,
        version: u64,
        kind: crate::ReferenceKind,
        id: &str,
    ) -> Result<(), String> {
        self.workspace.cancel_preparation(token, version, kind, id)
    }

    /// Read only the authenticated additional owner's reviewed claims.
    /// # Errors
    /// Denies invalid credentials or unavailable canonical state.
    pub fn additional_owner_claims(
        &self,
        token: &str,
    ) -> Result<crate::ReviewedOwnerContextSnapshot, String> {
        self.workspace.additional_owner_claims(token)
    }

    /// Correct one claim through the existing versioned owner transaction.
    /// # Errors
    /// Denies stale versions, invalid credentials or invalid corrections.
    pub fn correct_additional_owner_claim(
        &self,
        token: &str,
        version: u64,
        id: &vpr_domain::ClaimId,
        statement: String,
        kind: vpr_domain::ClaimKind,
    ) -> Result<(), String> {
        self.workspace.correct_additional_owner_claim(
            token,
            version,
            id,
            statement,
            kind,
            &self.visitors,
        )
    }

    /// Add explicitly reviewed material through the existing owner transaction.
    /// # Errors
    /// Denies stale versions, invalid credentials or invalid material.
    pub fn add_additional_owner_claim(
        &self,
        token: &str,
        version: u64,
        statement: String,
        kind: vpr_domain::ClaimKind,
    ) -> Result<(), String> {
        self.workspace
            .add_additional_owner_claim(token, version, statement, kind, &self.visitors)
    }

    /// Hide or erase reviewed material through the canonical owner transaction.
    /// # Errors
    /// Denies stale versions, invalid credentials or invalid claim transitions.
    pub fn change_additional_owner_claim_visibility(
        &self,
        token: &str,
        version: u64,
        id: &vpr_domain::ClaimId,
        delete: bool,
    ) -> Result<(), String> {
        self.workspace.change_additional_owner_claim_visibility(
            token,
            version,
            id,
            delete,
            &self.visitors,
        )
    }

    /// Persist the authenticated owner's spending ceiling.
    ///
    /// # Errors
    /// Denies stale Persona, invalid owner or insufficient ceiling.
    pub fn set_budget_limit(
        &self,
        owner_token: &str,
        expected_persona_version: u64,
        limit: u64,
        currency: vpr_policy::tariffs::Currency,
    ) -> Result<(), String> {
        self.workspace
            .set_budget_limit(owner_token, expected_persona_version, limit, currency)
    }

    /// Withdraw representation rights and stop affected visitor transports.
    ///
    /// # Errors
    /// Denies stale Persona, invalid owner or unknown representation.
    pub fn revoke_representation(
        &self,
        owner_token: &str,
        expected_persona_version: u64,
        representation_id: &str,
    ) -> Result<(), String> {
        let pending = self.workspace.revoke_representation(
            owner_token,
            expected_persona_version,
            representation_id,
            &self.visitors,
        )?;
        pending.revoke();
        Ok(())
    }

    /// The caller supplies a server-owned readiness verifier. No browser boolean
    /// can authorize publication. The service rechecks the exact `PersonaVersion`.
    ///
    /// # Errors
    /// Refuses stale Persona, failed readiness, or unauthorized publication.
    pub fn publish(
        &self,
        owner_token: &str,
        expected_persona_version: u64,
        verify_readiness: impl FnOnce() -> Result<(), String>,
    ) -> Result<String, String> {
        let status = self.workspace.owner_status(owner_token)?;
        if status.persona_version != expected_persona_version {
            return Err("STALE_PERSONA_VERSION".into());
        }
        verify_readiness()?;
        self.workspace
            .publish(owner_token, expected_persona_version, true)
    }

    /// # Errors
    /// Refuses invalid owner or failed durable commit.
    /// After the durable mutation, registered visitor transports are stopped.
    pub fn pause(&self, owner_token: &str) -> Result<(), String> {
        let pending = self
            .workspace
            .pause_and_collect_revocations(owner_token, &self.visitors)?;
        pending.revoke();
        Ok(())
    }

    /// # Errors
    /// Refuses invalid owner or failed durable commit.
    /// After the durable mutation, registered visitor transports are stopped.
    pub fn unpublish(&self, owner_token: &str) -> Result<(), String> {
        let pending = self
            .workspace
            .unpublish_and_collect_revocations(owner_token, &self.visitors)?;
        pending.revoke();
        Ok(())
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn owner_controller_exposes_same_visitor_registry_handle() {
        let controller = Rt1OwnerController::new();
        let first = controller.visitor_sessions();
        let second = controller.visitor_sessions();
        assert!(Arc::ptr_eq(&first, &second));
        let independent_controller = Rt1OwnerController::new();
        assert!(Arc::ptr_eq(
            &first,
            &independent_controller.visitor_sessions()
        ));
    }

    #[test]
    fn unauthorized_owner_cannot_trigger_readiness_or_publish() {
        let controller = Rt1OwnerController::new();
        let token = "0".repeat(64);
        let mut readiness_called = false;
        let result = controller.publish(&token, 1, || {
            readiness_called = true;
            Ok(())
        });
        assert!(result.is_err());
        assert!(!readiness_called);
        assert!(controller.status(&token).is_err());
        assert!(controller.pause(&token).is_err());
        assert!(controller.unpublish(&token).is_err());
    }
}
