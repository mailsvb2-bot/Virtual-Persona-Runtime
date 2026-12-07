use std::sync::Arc;
use std::time::Duration;

use vpr_domain::{PersonaId, RealtimeSession, RealtimeSessionState, Rt0ReasonCode, SessionId};
use vpr_policy::{ConsentState, EffectiveAuthority};

use crate::authority::{AuthorizationController, EgressPolicyController};
use crate::cancellable_tcp_writer::TcpWriteRevocation;
use crate::clock::{RuntimeClock, SystemClock};
use crate::error::RuntimeDenyReason;
use crate::execution_gate::{SessionExecutionGate, TcpResponseRegistration};
use crate::media_timeline::MediaTimeline;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSecurityConfig {
    effective_authority: EffectiveAuthority,
    expires_at_millis: Option<u64>,
    provider_policy_allows: bool,
    consent: ConsentState,
    local_only_required: bool,
}

impl SessionSecurityConfig {
    #[must_use]
    pub const fn new(
        effective_authority: EffectiveAuthority,
        expires_at_millis: Option<u64>,
        provider_policy_allows: bool,
        consent: ConsentState,
        local_only_required: bool,
    ) -> Self {
        Self {
            effective_authority,
            expires_at_millis,
            provider_policy_allows,
            consent,
            local_only_required,
        }
    }
}

/// A revocation-only authority handle for HTTP termination paths that cannot wait
/// for a voice worker holding the Owner Lab engine mutex.
#[derive(Debug, Clone)]
pub struct SessionRevocationHandle {
    authorization: AuthorizationController,
    gate: SessionExecutionGate,
}

impl SessionRevocationHandle {
    /// Invalidates all previously issued turn/provider permits without locking the owner engine.
    ///
    /// # Errors
    /// Returns a stable denial reason if the shared authorization cannot be revoked.
    pub fn revoke_authority(&self) -> Result<(), Rt0ReasonCode> {
        self.authorization
            .revoke()
            .map_err(RuntimeDenyReason::reason_code)
    }

    /// Register the actual client TCP writer for an in-flight HTTP response.
    /// A concurrent session revoke is serialized with this admission and
    /// immediately shuts down every registered writer. This is LOCAL response
    /// cancellation, not evidence of remote RTP sender termination.
    ///
    /// # Errors
    /// Rejects a revoked session or an unavailable execution gate.
    pub fn register_tcp_response_writer(
        &self,
        writer: TcpWriteRevocation,
    ) -> Result<TcpResponseRegistration, Rt0ReasonCode> {
        let Ok(_admission) = self.gate.read() else {
            writer.revoke();
            return Err(Rt0ReasonCode::InternalError);
        };
        let revoked = self.authorization.is_revoked().map_err(|error| {
            writer.revoke();
            RuntimeDenyReason::reason_code(error)
        })?;
        if revoked {
            writer.revoke();
            return Err(Rt0ReasonCode::InvalidStateTransition);
        }
        self.gate
            .register_tcp_response_writer_locked(writer)
            .map_err(|()| Rt0ReasonCode::InternalError)
    }

    /// Bounded proof that locally admitted provider calls have returned.
    /// This does NOT attest remote RTP sender shutdown.
    #[must_use]
    pub fn await_provider_quiescence(&self, timeout: Duration) -> bool {
        self.gate.await_provider_quiescence(timeout)
    }
}

#[derive(Debug)]
pub struct ActiveSession {
    pub(crate) session: RealtimeSession,
    pub(crate) authorization: AuthorizationController,
    pub(crate) egress_policy: EgressPolicyController,
    pub(crate) clock: Arc<dyn RuntimeClock>,
    pub(crate) gate: SessionExecutionGate,
    pub(crate) media_timeline: MediaTimeline,
}

impl ActiveSession {
    /// Bind the owner accounting capability before any turn can be created.
    ///
    /// # Errors
    /// Rejects an active session or a second binding.
    pub fn bind_provider_accounting(
        &mut self,
        accounting: Arc<dyn crate::ProviderAccounting>,
    ) -> Result<(), Rt0ReasonCode> {
        if self.session.state() != RealtimeSessionState::Created {
            return Err(Rt0ReasonCode::InvalidStateTransition);
        }
        self.gate
            .bind_accounting(accounting)
            .map_err(|()| Rt0ReasonCode::InvalidStateTransition)
    }

    /// A generation-scoped revoke-only capability, safe to call while the mutable
    /// session/owner engine is busy in a long-running STT or LLM operation.
    #[must_use]
    pub fn revocation_handle(&self) -> SessionRevocationHandle {
        SessionRevocationHandle {
            authorization: self.authorization.clone(),
            gate: self.gate.clone(),
        }
    }

    #[must_use]
    pub fn new(id: SessionId, persona_id: PersonaId, security: SessionSecurityConfig) -> Self {
        Self::with_clock(id, persona_id, security, Arc::new(SystemClock))
    }

    pub(crate) fn with_clock(
        id: SessionId,
        persona_id: PersonaId,
        security: SessionSecurityConfig,
        clock: Arc<dyn RuntimeClock>,
    ) -> Self {
        let gate = SessionExecutionGate::default();
        let media_timeline = MediaTimeline::new(id.clone());
        let authorization = AuthorizationController::new(
            security.expires_at_millis,
            security.effective_authority,
            gate.clone(),
        );
        let egress_policy = EgressPolicyController::new(
            security.provider_policy_allows,
            security.consent,
            security.local_only_required,
            gate.clone(),
        );
        Self {
            session: RealtimeSession::new(id, persona_id),
            authorization,
            egress_policy,
            clock,
            gate,
            media_timeline,
        }
    }

    #[must_use]
    pub fn state(&self) -> RealtimeSessionState {
        self.session.state()
    }

    #[must_use]
    pub fn id(&self) -> &SessionId {
        self.session.id()
    }

    /// Activates a newly created runtime session.
    ///
    /// # Errors
    /// Returns `INVALID_STATE_TRANSITION` unless the session can become active.
    pub fn activate(&mut self) -> Result<(), Rt0ReasonCode> {
        self.session
            .transition(RealtimeSessionState::Active)
            .map_err(|_| Rt0ReasonCode::InvalidStateTransition)
    }

    /// Starts graceful session draining.
    ///
    /// # Errors
    /// Returns `INVALID_STATE_TRANSITION` unless the session is active.
    pub fn begin_draining(&mut self) -> Result<(), Rt0ReasonCode> {
        self.session
            .transition(RealtimeSessionState::Draining)
            .map_err(|_| Rt0ReasonCode::InvalidStateTransition)
    }

    /// Revokes the session and its shared authorization before publishing the revoked state.
    ///
    /// # Errors
    /// Returns a stable RT0 reason if revocation cannot be applied safely.
    pub fn revoke(&mut self) -> Result<(), Rt0ReasonCode> {
        let mut candidate = self.session.clone();
        candidate
            .transition(RealtimeSessionState::Revoked)
            .map_err(|_| Rt0ReasonCode::InvalidStateTransition)?;
        self.authorization
            .revoke()
            .map_err(RuntimeDenyReason::reason_code)?;
        self.session = candidate;
        Ok(())
    }

    /// Closes a draining or revoked session and revokes any remaining authority.
    ///
    /// # Errors
    /// Returns a stable RT0 reason if closing cannot be applied safely.
    pub fn close(&mut self) -> Result<(), Rt0ReasonCode> {
        let mut candidate = self.session.clone();
        candidate
            .transition(RealtimeSessionState::Closed)
            .map_err(|_| Rt0ReasonCode::InvalidStateTransition)?;
        self.authorization
            .revoke()
            .map_err(RuntimeDenyReason::reason_code)?;
        self.session = candidate;
        Ok(())
    }

    /// Replaces current session consent.
    ///
    /// # Errors
    /// Returns a stable RT0 reason if policy state cannot be updated.
    pub fn set_consent(&self, consent: ConsentState) -> Result<(), Rt0ReasonCode> {
        self.egress_policy
            .set_consent(consent)
            .map_err(RuntimeDenyReason::reason_code)
    }

    /// Replaces current provider-policy compatibility.
    ///
    /// # Errors
    /// Returns a stable RT0 reason if policy state cannot be updated.
    pub fn set_provider_policy_allows(&self, allows: bool) -> Result<(), Rt0ReasonCode> {
        self.egress_policy
            .set_provider_policy_allows(allows)
            .map_err(RuntimeDenyReason::reason_code)
    }

    /// Replaces the current local-only requirement.
    ///
    /// # Errors
    /// Returns a stable RT0 reason if policy state cannot be updated.
    pub fn set_local_only_required(&self, required: bool) -> Result<(), Rt0ReasonCode> {
        self.egress_policy
            .set_local_only_required(required)
            .map_err(RuntimeDenyReason::reason_code)
    }

    /// Replaces canonical effective authority, rotates the epoch, and cancels work bound to it.
    ///
    /// # Errors
    /// Returns `INVALID_STATE_TRANSITION` unless the session is active, or a stable RT0 reason
    /// if the authoritative state cannot be replaced safely.
    pub fn replace_authority(
        &self,
        effective_authority: EffectiveAuthority,
        expires_at_millis: Option<u64>,
    ) -> Result<(), Rt0ReasonCode> {
        if self.session.state() != RealtimeSessionState::Active {
            return Err(Rt0ReasonCode::InvalidStateTransition);
        }
        self.authorization
            .replace_authority(effective_authority, expires_at_millis)
            .map_err(RuntimeDenyReason::reason_code)
    }

    /// Rebases provider/device media mappings onto a new canonical session timeline epoch.
    ///
    /// Existing turns retain their old epoch and fail closed if they attempt to emit new media.
    ///
    /// # Errors
    /// Returns `INVALID_STATE_TRANSITION` unless the session is active, or `INTERNAL_ERROR` on
    /// clock/timeline overflow.
    pub fn rebase_media_timeline(&self) -> Result<u64, Rt0ReasonCode> {
        if self.session.state() != RealtimeSessionState::Active {
            return Err(Rt0ReasonCode::InvalidStateTransition);
        }
        let _execution = self
            .gate
            .write()
            .map_err(|()| Rt0ReasonCode::InternalError)?;
        let now_millis = self
            .clock
            .now_millis()
            .ok_or(Rt0ReasonCode::InternalError)?;
        self.media_timeline
            .rebase(now_millis)
            .map_err(|_| Rt0ReasonCode::InternalError)
    }

    /// Rotates the active authorization epoch and invalidates all work bound to the old epoch.
    ///
    /// # Errors
    /// Returns `INVALID_STATE_TRANSITION` unless the session is active, or a stable RT0 reason
    /// if the authoritative authorization state cannot be replaced safely.
    pub fn refresh_authorization(
        &self,
        expires_at_millis: Option<u64>,
    ) -> Result<(), Rt0ReasonCode> {
        if self.session.state() != RealtimeSessionState::Active {
            return Err(Rt0ReasonCode::InvalidStateTransition);
        }
        self.authorization
            .replace(expires_at_millis)
            .map_err(RuntimeDenyReason::reason_code)
    }
}
