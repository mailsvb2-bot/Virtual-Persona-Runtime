use vpr_domain::RealtimeSessionState;

use super::{ConversationReadiness, LabSessionAudience, LabStatus, OwnerContextState, TextEgress};
use crate::owner_context::ReviewedOwnerContext;

impl super::OwnerLabEngine {
    #[must_use]
    pub fn status(&self) -> LabStatus {
        LabStatus {
            session_state: self.session.as_ref().map_or_else(
                || "none".to_owned(),
                |session| state_name(session.state()).to_owned(),
            ),
            avatar_open: self
                .avatar
                .as_ref()
                .is_some_and(|handle| !handle.is_closed()),
            egress_enabled: self.egress_enabled,
            text_egress: if self.text_egress_enabled {
                TextEgress::Permitted
            } else {
                TextEgress::Denied
            },
            conversation_readiness: if self.reviewed_owner_context.is_none() {
                ConversationReadiness::None
            } else {
                match (self.llm.is_some(), self.stt.is_some()) {
                    (true, true) => ConversationReadiness::TextAndVoice,
                    (true, false) => ConversationReadiness::Text,
                    (false, _) => ConversationReadiness::None,
                }
            },
            greeting_available: self.tts.is_some(),
            modality_readiness: self.readiness.snapshot(),
            session_audience: self.session_audience,
            owner_context_state: if self.reviewed_owner_context.is_some() {
                OwnerContextState::Reviewed
            } else {
                OwnerContextState::Missing
            },
            persona_version: self.persona_identity().version().get(),
            reviewed_owner_claims: if self.session_audience == Some(LabSessionAudience::Visitor) {
                0
            } else {
                self.reviewed_owner_context
                    .as_ref()
                    .map_or(0, ReviewedOwnerContext::claim_count)
            },
        }
    }

    /// Descriptor of the configured realtime avatar, not a readiness receipt.
    #[must_use]
    pub fn realtime_avatar_descriptor(&self) -> vpr_integration::ProviderDescriptor {
        self.provider.descriptor()
    }

    /// The reviewed identity used for all subsequent runtime turn snapshots.
    #[must_use]
    pub fn reviewed_persona_binding(&self) -> Option<(&str, u64)> {
        self.reviewed_owner_context.as_ref().map(|context| {
            (
                context.identity().id().as_str(),
                context.identity().version().get(),
            )
        })
    }
}

pub(super) const fn state_name(state: RealtimeSessionState) -> &'static str {
    match state {
        RealtimeSessionState::Created => "created",
        RealtimeSessionState::Active => "active",
        RealtimeSessionState::Draining => "draining",
        RealtimeSessionState::Revoked => "revoked",
        RealtimeSessionState::Closed => "closed",
    }
}
