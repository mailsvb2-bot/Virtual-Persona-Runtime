//! Canonical D-ID V2 allocation, private Echo OPEN and compensation.
use crate::protocol::CreateV2SessionResponse;
use crate::response_json::decode_json_response;
use crate::session_termination::{close_owned_locked, reconcile_pending, valid_session_id};
use crate::{DidAgentStreamsAvatar, expect_success, invalid_response, policy_denied, unavailable};
use vpr_integration::{CancellationProbe, ProviderError, ProviderErrorKind, RealtimeAvatarSession};

impl DidAgentStreamsAvatar {
    pub(super) fn create_livekit_session(
        &self,
        cancellation: &dyn CancellationProbe,
    ) -> Result<RealtimeAvatarSession, ProviderError> {
        Self::ensure_active(cancellation)?;
        let backend = self.echo_backend.as_ref().ok_or_else(policy_denied)?;
        reconcile_pending(self)?;
        let _create = self.echo_sessions.begin_create()?;
        let request = self
            .authorized(self.client.post(self.v2_sessions_url()?))
            .json(&serde_json::json!({"session_type": "echo"}));
        let response = request.send().map_err(|error| {
            let _ = self.echo_sessions.mark_unknown_allocation();
            ProviderError {
                kind: if error.is_timeout() {
                    ProviderErrorKind::Timeout
                } else {
                    ProviderErrorKind::Unavailable
                },
                retryable: false,
            }
        })?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            if status == 408 || status == 429 || (500..=599).contains(&status) {
                self.echo_sessions.mark_unknown_allocation()?;
                return Err(ProviderError {
                    kind: if status == 408 {
                        ProviderErrorKind::Timeout
                    } else {
                        ProviderErrorKind::Unavailable
                    },
                    retryable: false,
                });
            }
            return expect_success(response).map(|_| unreachable!());
        }

        // Extract the authenticated identity before validating viewer grants.
        let raw: serde_json::Value = decode_json_response(response, None).map_err(|error| {
            let _ = self.echo_sessions.mark_unknown_allocation();
            ProviderError {
                kind: error.kind,
                retryable: false,
            }
        })?;
        let Some(id) = raw
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| valid_session_id(id))
            .map(str::to_owned)
        else {
            self.echo_sessions.mark_unknown_allocation()?;
            return Err(invalid_response());
        };
        let lock = self.echo_sessions.session_stop_lock(&id)?;
        let _guard = lock.lock().map_err(|_| invalid_response())?;
        // Never compensate a duplicate id: it may belong to a prior visitor.
        self.echo_sessions.reserve_allocation(&id)?;
        let prepared = (|| {
            if status != 201 {
                return Err(invalid_response());
            }
            let body: CreateV2SessionResponse =
                serde_json::from_value(raw).map_err(|_| invalid_response())?;
            let secret = body
                .echo_token
                .as_deref()
                .filter(|token| !token.trim().is_empty())
                .ok_or_else(invalid_response)?
                .to_owned();
            let url = body.session_url.clone();
            let session: RealtimeAvatarSession = body.try_into()?;
            if cancellation.is_cancelled() {
                return Err(unavailable());
            }
            self.echo_sessions.open_allocated_locked(
                backend.as_ref(),
                &id,
                &url,
                &secret,
                cancellation,
            )?;
            if cancellation.is_cancelled() {
                return Err(unavailable());
            }
            Ok(session)
        })();
        match prepared {
            Ok(session) => Ok(session),
            Err(error) => {
                let _ = close_owned_locked(self, &id);
                Err(ProviderError {
                    kind: error.kind,
                    retryable: false,
                })
            }
        }
    }
}
