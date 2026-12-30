//! Exact privacy operations through the same memory HTTP and visitor owners.
use super::{
    AppState, Arc, Duration, HttpResponse, MemoryActionContext, MemoryAdmission, MemoryError,
    Rt1VisitorConversation, denied, error_response, json_response,
};

/// Select the exact admitted caller, even if it is unbound or bound to
/// another key, plus the other active sessions using the operated credential.
fn privacy_stop_targets<T>(
    mut snapshot: Vec<(String, Arc<T>)>,
    caller_id: &str,
    caller: &Arc<T>,
    matches_token: impl Fn(&T) -> bool,
) -> Result<Vec<(String, Arc<T>)>, ()> {
    if snapshot
        .iter()
        .any(|(id, session)| id == caller_id && !Arc::ptr_eq(session, caller))
    {
        return Err(());
    }
    snapshot.retain(|(id, session)| id != caller_id && matches_token(session));
    // Include the authorized caller exactly once; a concurrent close must
    // have a terminal receipt before the operation can report success.
    snapshot.insert(0, (caller_id.to_owned(), Arc::clone(caller)));
    Ok(snapshot)
}

/// Freeze LLM egress for this key, then close the exact privacy caller and
/// other bindings using the existing canonical conversation STOP owner.
/// No provider I/O under the HTTP registry lock. A failure remains retryable.
fn stop_bound_memory_sessions(
    state: &AppState,
    token: &str,
    caller_id: &str,
    caller: &Arc<Rt1VisitorConversation>,
    admission: &MemoryAdmission<'_>,
) -> Result<bool, HttpResponse> {
    if !admission.matches(token) {
        return Err(error_response(503, "RT1_MEMORY_FENCE_UNAVAILABLE"));
    }
    let mut confirmed = admission.seal_and_drain(Duration::from_millis(500))?;
    let active: Vec<_> = state
        .rt1
        .conversations
        .lock()
        .iter()
        .map(|(id, conversation)| (id.clone(), Arc::clone(conversation)))
        .collect();
    let Ok(matches) = privacy_stop_targets(active, caller_id, caller, |session| {
        session.memory_credential_matches(token)
    }) else {
        return Ok(false);
    };
    for (id, conversation) in matches {
        let stopped = conversation.revoke_memory_session();
        if state
            .rt1
            .finalize_visitor_stop(&id, &conversation, stopped)
            .is_err()
        {
            confirmed = false;
        }
    }
    Ok(confirmed)
}

pub(super) fn handle_privacy_action(
    path: &str,
    ctx: &MemoryActionContext<'_>,
) -> Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse> {
    let (db, principal, token, body, state) =
        (ctx.db, ctx.principal, ctx.token, ctx.body, ctx.state);
    let conversation = Arc::clone(ctx.conversation);
    let stopped = if ctx.admission.is_privacy() {
        stop_bound_memory_sessions(state, token, &body.session_id, &conversation, ctx.admission)?
    } else {
        false
    };
    match path {
        "/api/rt1/visitor/memory/consent" => {
            let enabled = body
                .enabled
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            if !enabled {
                let revision = db.set_consent(principal, false).map_err(denied)?;
                return if stopped {
                    let _ = ctx.admission.complete_privacy();
                    Ok((
                        json_response(
                            200,
                            &serde_json::json!({"ok":true,
                        "consent":false,"revision":revision,"session_stopped":true}),
                        ),
                        conversation,
                    ))
                } else {
                    Err(error_response(502, "RT1_MEMORY_REMOTE_STOP_UNCONFIRMED"))
                };
            }
            let revision = db.set_consent(principal, true).map_err(denied)?;
            conversation
                .authorize_memory_action()
                .map_err(|_| error_response(409, "RT1_VISITOR_REVOKED"))?;
            Ok((
                json_response(
                    200,
                    &serde_json::json!({"ok":true,"consent":true,"revision":revision}),
                ),
                conversation,
            ))
        }
        "/api/rt1/visitor/memory/erase" => {
            db.erase_visitor(principal).map_err(denied)?;
            if stopped {
                let _ = ctx.admission.complete_privacy();
                Ok((
                    json_response(
                        200,
                        &serde_json::json!({"ok":true,"erased":true,
                    "session_stopped":true}),
                    ),
                    conversation,
                ))
            } else {
                Err(error_response(502, "RT1_MEMORY_REMOTE_STOP_UNCONFIRMED"))
            }
        }
        "/api/rt1/visitor/memory/rotate" => {
            if !stopped {
                return Err(error_response(502, "RT1_MEMORY_REMOTE_STOP_UNCONFIRMED"));
            }
            let replacement = db.rotate_credential(token).map_err(|error| {
                if error == MemoryError::Unavailable {
                    error_response(503, "RT1_MEMORY_ROTATION_UNCONFIRMED")
                } else {
                    denied(error)
                }
            })?;
            // A confirmed new key must not be hidden by a later poisoned
            // registry: the poisoned registry already refuses every admission.
            let _ = ctx.admission.complete_privacy();
            // The canonical STOP has revoked this conversation. Return the
            // replacement credential directly: a post-STOP session authorize
            // would fail and irretrievably hide the newly issued secret.
            Ok((
                json_response(
                    200,
                    &serde_json::json!({
                        "ok":true,"memory_token":replacement,"session_stopped":true
                    }),
                ),
                conversation,
            ))
        }
        "/api/rt1/visitor/memory/revoke" => {
            db.revoke_credential(token).map_err(denied)?;
            // This key is durably invalid; preserving its old revoked Arc
            // is sufficient even when remote STOP needs reconciliation.
            let _ = ctx.admission.complete_privacy();
            if stopped {
                Ok((
                    json_response(
                        200,
                        &serde_json::json!({"ok":true,"revoked":true,
                    "session_stopped":true}),
                    ),
                    conversation,
                ))
            } else {
                Err(error_response(502, "RT1_MEMORY_REMOTE_STOP_UNCONFIRMED"))
            }
        }
        _ => Err(error_response(404, "RT1_MEMORY_ROUTE_NOT_FOUND")),
    }
}

#[cfg(test)]
mod privacy_stop_tests {
    use super::privacy_stop_targets;
    use std::sync::Arc;

    #[test]
    fn exact_caller_plus_other_same_key_only() {
        for caller_binding in [None, Some("other"), Some("operated")] {
            let caller = Arc::new(caller_binding);
            let same = Arc::new(Some("operated"));
            let foreign = Arc::new(Some("other"));
            let snapshot = vec![
                ("caller".to_owned(), Arc::clone(&caller)),
                ("same".to_owned(), Arc::clone(&same)),
                ("foreign".to_owned(), Arc::clone(&foreign)),
            ];
            let selected = privacy_stop_targets(snapshot, "caller", &caller, |binding| {
                *binding == Some("operated")
            })
            .unwrap();
            assert_eq!(selected.len(), 2);
            assert_eq!(selected[0].0, "caller");
            assert!(Arc::ptr_eq(&selected[0].1, &caller));
            assert_eq!(selected[1].0, "same");
            assert!(Arc::ptr_eq(&selected[1].1, &same));
        }
    }

    #[test]
    fn detached_caller_remains_a_target_but_replacement_is_never_included() {
        let caller = Arc::new(None::<&str>);
        let replacement = Arc::new(Some("operated"));
        let selected = privacy_stop_targets(vec![], "caller", &caller, |_| false).unwrap();
        assert_eq!(selected.len(), 1);
        assert!(Arc::ptr_eq(&selected[0].1, &caller));
        assert!(
            privacy_stop_targets(
                vec![("caller".to_owned(), replacement)],
                "caller",
                &caller,
                |_| true
            )
            .is_err()
        );
    }
}
