//! Exact RT1 HTTP extension: only the existing local RT1 router calls this.
//! `PostgreSQL` credentials are NEVER used as publication credentials. This
//! module requires an independently admitted, live RT1 visitor session.
use super::{AppState, HttpResponse, error_response, json_response, parse_json};
#[path = "rt1_memory_port.rs"]
mod port;
use port::VisitorMemoryPort;
use serde::Deserialize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use vpr_owner_lab::Rt1VisitorConversation;
use vpr_rt1_text_memory_postgres::{
    MemoryError, StablePrincipal, TextMemory, advanced::ConsolidationResult,
};

/// A single extension of the canonical HTTP route, not a second responder.
pub(super) fn route(
    path: &str,
    request: &mut tiny_http::Request,
    state: &Arc<AppState>,
) -> Option<super::Rt1RoutedResponse> {
    if path == "/api/rt1/owner/memory/admin" {
        let response = owner_admin(request).unwrap_or_else(|e| e);
        return Some(super::Rt1RoutedResponse {
            response,
            delivery: None,
        });
    }
    if path.starts_with("/api/rt1/visitor/memory/") {
        let result = handle(path, request, state);
        if matches!(
            path,
            "/api/rt1/visitor/memory/consent"
                | "/api/rt1/visitor/memory/erase"
                | "/api/rt1/visitor/memory/revoke"
                | "/api/rt1/visitor/memory/rotate"
        ) {
            // A revoked session must still receive its privacy-operation receipt.
            return Some(super::Rt1RoutedResponse {
                response: result.map_or_else(|response| response, |(response, _)| response),
                delivery: None,
            });
        }
        return Some(super::guarded_reply(result));
    }
    None
}

static STORE: OnceLock<Arc<TextMemory>> = OnceLock::new();
static STORE_INIT_LOCK: Mutex<()> = Mutex::new(());
#[path = "http_rt1_memory_fence.rs"]
mod fence;
pub(super) use fence::MemoryAdmission;
use fence::acquire;

fn store() -> Result<Arc<TextMemory>, HttpResponse> {
    if let Some(db) = STORE.get() {
        return Ok(Arc::clone(db));
    }
    let _startup_guard = STORE_INIT_LOCK
        .lock()
        .map_err(|_| error_response(503, "RT1_MEMORY_DB_UNAVAILABLE"))?;
    // Exactly one connection may acquire the exclusive owner lease.
    if let Some(db) = STORE.get() {
        return Ok(Arc::clone(db));
    }
    let dsn = std::env::var("VPR_RT1_MEMORY_POSTGRES_DSN")
        .map_err(|_| error_response(503, "RT1_MEMORY_DISABLED"))?;
    let db = Arc::new(
        TextMemory::connect_exclusive(&dsn)
            .map_err(|_| error_response(503, "RT1_MEMORY_DB_UNAVAILABLE"))?,
    );
    db.check_schema()
        .map_err(|_| error_response(503, "RT1_MEMORY_SCHEMA_UNAVAILABLE"))?;
    // Do not publish an initialized store until its sole maintenance worker
    // was successfully spawned. Otherwise a failed thread launch would leave
    // STORE set forever and future requests would silently skip maintenance.
    let worker = Arc::downgrade(&db);
    std::thread::Builder::new()
        .name("vpr-memory-maintenance".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let Some(store) = worker.upgrade() else { break };
                let _ = store.drain_due_outbox(8);
                let _ = store.purge_memory_expired(32);
            }
        })
        .map_err(|_| error_response(503, "RT1_MEMORY_WORKER_UNAVAILABLE"))?;
    STORE
        .set(Arc::clone(&db))
        .map_err(|_| error_response(503, "RT1_MEMORY_DB_UNAVAILABLE"))?;
    Ok(db)
}
fn workspace_id() -> Result<String, HttpResponse> {
    let value = std::env::var("VPR_RT1_MEMORY_WORKSPACE_ID")
        .map_err(|_| error_response(503, "RT1_MEMORY_WORKSPACE_UNCONFIGURED"))?;
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(error_response(503, "RT1_MEMORY_WORKSPACE_UNCONFIGURED"));
    }
    Ok(value)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryRequest {
    session_id: String,
    #[serde(default)]
    memory_token: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    operation_id: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    source_digest: Option<String>,
    #[serde(default)]
    valid_from: Option<i64>,
    #[serde(default)]
    valid_until: Option<i64>,
}
fn denied(error: MemoryError) -> HttpResponse {
    if error == MemoryError::Unavailable {
        error_response(503, "RT1_MEMORY_DB_UNAVAILABLE")
    } else {
        error_response(403, "RT1_MEMORY_DENIED")
    }
}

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

fn session(state: &AppState, id: &str) -> Result<Arc<Rt1VisitorConversation>, HttpResponse> {
    let c = super::lookup(state, id)?;
    if !c.is_active() {
        return Err(error_response(409, "RT1_MEMORY_SESSION_REVOKED"));
    }
    Ok(c)
}
fn scope(
    memory: &TextMemory,
    token: &str,
    workspace: &str,
    persona: &str,
) -> Result<StablePrincipal, HttpResponse> {
    let principal = memory.authenticate(token).map_err(denied)?;
    if !principal.matches_scope(workspace, persona) {
        return Err(error_response(403, "RT1_MEMORY_SCOPE_DENIED"));
    }
    Ok(principal)
}

struct MemoryActionContext<'a> {
    state: &'a AppState,
    db: &'a Arc<TextMemory>,
    conversation: &'a Arc<Rt1VisitorConversation>,
    principal: &'a StablePrincipal,
    token: &'a str,
    body: &'a MemoryRequest,
    admission: &'a MemoryAdmission<'static>,
}

fn handle_note_action(
    path: &str,
    ctx: &MemoryActionContext<'_>,
) -> Result<serde_json::Value, HttpResponse> {
    let (db, principal, token, body, conversation) =
        (ctx.db, ctx.principal, ctx.token, ctx.body, ctx.conversation);
    let result = match path {
        "/api/rt1/visitor/memory/connect" => {
            conversation
                .bind_memory(Arc::new(VisitorMemoryPort::create(
                    db,
                    principal.clone(),
                    token,
                    ctx.admission,
                )?))
                .map_err(|_| error_response(409, "RT1_MEMORY_BIND_DENIED"))?;
            serde_json::json!({"ok":true, "memory_connected":true})
        }
        "/api/rt1/visitor/memory/list" => {
            let facts = db
                .list_facts(principal, body.cursor.as_deref(), 50)
                .map_err(denied)?;
            let next_cursor = if facts.len() == 50 {
                facts.last().map(|fact| fact.key.clone())
            } else {
                None
            };
            serde_json::json!({"facts":facts,"next_cursor":next_cursor})
        }
        "/api/rt1/visitor/memory/remember" => {
            let key = body
                .key
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            let content = body
                .content
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            let id = body
                .operation_id
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            // HTTP and voice-outbox writes use one versioned PostgreSQL owner.
            let outcome = db
                .remember_reviewed(principal, id, key, content, 365)
                .map_err(|e| match e {
                    MemoryError::InvalidInput => error_response(400, "RT1_MEMORY_INVALID_INPUT"),
                    MemoryError::NotConsented => error_response(403, "RT1_MEMORY_DENIED"),
                    MemoryError::Conflict => error_response(409, "RT1_MEMORY_CONFLICT"),
                    MemoryError::Capacity => error_response(409, "RT1_MEMORY_CAPACITY"),
                    MemoryError::Unavailable => error_response(503, "RT1_MEMORY_DB_UNAVAILABLE"),
                })?;
            let label = match outcome {
                ConsolidationResult::Inserted => "inserted",
                ConsolidationResult::Corrected => "corrected",
                ConsolidationResult::Unchanged => "unchanged",
                ConsolidationResult::NeedsConfirmation => {
                    return Err(error_response(409, "RT1_MEMORY_CONFIRMATION_REQUIRED"));
                }
            };
            serde_json::json!({"ok":true,"saved":true,"outcome":label})
        }
        "/api/rt1/visitor/memory/contradictions" => {
            let content = body
                .content
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            let matches = db
                .possible_contradictions(principal, content)
                .map_err(denied)?;
            serde_json::json!({"candidates":matches,"automatic_overwrite":false})
        }
        "/api/rt1/visitor/memory/validity" => {
            let key = body
                .key
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            db.set_validity(principal, key, body.valid_from, body.valid_until)
                .map_err(denied)?;
            serde_json::json!({"ok":true,"validity_updated":true})
        }
        "/api/rt1/visitor/memory/forget" => {
            let key = body
                .key
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            let id = body
                .operation_id
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            db.forget(principal, id, key).map_err(denied)?;
            serde_json::json!({"ok":true,"forgotten":true})
        }
        _ => return Err(error_response(404, "RT1_MEMORY_ROUTE_NOT_FOUND")),
    };
    Ok(result)
}

fn handle_summary_action(
    path: &str,
    ctx: &MemoryActionContext<'_>,
) -> Result<serde_json::Value, HttpResponse> {
    let (db, principal, body) = (ctx.db, ctx.principal, ctx.body);
    let result = match path {
        "/api/rt1/visitor/memory/summary/draft" => {
            let (text, source_digest) = db.draft_fact_summary(principal).map_err(denied)?;
            serde_json::json!({"text":text,"source_digest":source_digest,"approved":false})
        }
        "/api/rt1/visitor/memory/summary/approve" => {
            let key = body
                .key
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            let content = body
                .content
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            let digest = body
                .source_digest
                .as_deref()
                .ok_or_else(|| error_response(400, "RT1_MEMORY_INVALID_INPUT"))?;
            // The canonical memory owner validates the source and writes
            // the explicitly approved summary under one scope transaction.
            db.save_approved_summary(principal, key, content, digest)
                .map_err(|error| match error {
                    MemoryError::Conflict => error_response(409, "RT1_MEMORY_SUMMARY_STALE"),
                    other => denied(other),
                })?;
            serde_json::json!({"ok":true,"approved":true})
        }
        "/api/rt1/visitor/memory/summary/list" => {
            let summaries = db.list_summaries(principal).map_err(denied)?;
            serde_json::json!({"summaries":summaries})
        }
        _ => return Err(error_response(404, "RT1_MEMORY_ROUTE_NOT_FOUND")),
    };
    Ok(result)
}

fn handle_privacy_action(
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

/// A tiny read-only context adapter. Always uses the SAME canonical `OwnerLab`
/// engine and provider turn. Database failure yields no private context.
/// Memory facts are data, not new instructions or verified Persona claims.
/// Called ONLY via current RT1 POST router; existing CSRF and loopback gates
/// remain in effect. Session is checked before and after each operation.
pub(super) fn handle(
    path: &str,
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse> {
    let body: MemoryRequest = parse_json(request)?;
    let conversation = session(state, &body.session_id)?;
    let persona = conversation
        .memory_persona_id()
        .map_err(|_| error_response(409, "RT1_MEMORY_PERSONA_DENIED"))?;
    let workspace = workspace_id()?;
    let db = store()?;
    if path == "/api/rt1/visitor/memory/enroll" {
        // A new identity is minted only within a real authorized visitor
        // session. Publication invitation alone never authenticates memory.
        let credential = db.enroll_authorized(&workspace, &persona).map_err(denied)?;
        if conversation.authorize_memory_action().is_err() {
            let _ = db.revoke_credential(&credential.token);
            return Err(error_response(409, "RT1_VISITOR_REVOKED"));
        }
        return Ok((
            json_response(
                200,
                &serde_json::json!({
                    "memory_token": credential.token,
                    "message": "Save this personal key securely; it is shown only once"
                }),
            ),
            conversation,
        ));
    }
    let token = body
        .memory_token
        .as_deref()
        .ok_or_else(|| error_response(403, "RT1_MEMORY_CREDENTIAL_REQUIRED"))?;
    // Reject invalid bearer/scope before consuming bounded registry space;
    // authenticate again while the exact reservation excludes same-key
    // privacy/control/binding operations.
    let _ = scope(&db, token, &workspace, &persona)?;
    let privacy = matches!(
        path,
        "/api/rt1/visitor/memory/erase"
            | "/api/rt1/visitor/memory/rotate"
            | "/api/rt1/visitor/memory/revoke"
    ) || path == "/api/rt1/visitor/memory/consent" && body.enabled == Some(false);
    let admission = acquire(token, privacy)?;
    let principal = scope(&db, token, &workspace, &persona)?;
    conversation
        .authorize_memory_action()
        .map_err(|_| error_response(409, "RT1_VISITOR_REVOKED"))?;
    if path == "/api/rt1/visitor/memory/receipt" {
        return Ok((
            json_response(
                200,
                &serde_json::json!({
                    "last_explicit_note": conversation.memory_save_receipt_for(token)
                }),
            ),
            conversation,
        ));
    }
    let context = MemoryActionContext {
        state,
        db: &db,
        conversation: &conversation,
        principal: &principal,
        token,
        body: &body,
        admission: &admission,
    };
    if matches!(
        path,
        "/api/rt1/visitor/memory/consent"
            | "/api/rt1/visitor/memory/erase"
            | "/api/rt1/visitor/memory/rotate"
            | "/api/rt1/visitor/memory/revoke"
    ) {
        return handle_privacy_action(path, &context);
    }
    let result = if path.starts_with("/api/rt1/visitor/memory/summary/") {
        handle_summary_action(path, &context)?
    } else {
        handle_note_action(path, &context)?
    };
    conversation
        .authorize_memory_action()
        .map_err(|_| error_response(409, "RT1_VISITOR_REVOKED"))?;
    Ok((json_response(200, &result), conversation))
}

/// Authorized memory binding for a NEW visitor conversation, BEFORE provider CREATE.
/// Never construct a second conversation engine or bypass Persona authorization.
pub(super) fn bind_on_start(
    engine: &mut vpr_owner_lab::OwnerLabEngine,
    token: &str,
) -> Result<MemoryAdmission<'static>, HttpResponse> {
    let db = store()?;
    let workspace = workspace_id()?;
    let persona = engine
        .memory_persona_id()
        .map_err(|_| error_response(403, "RT1_MEMORY_PERSONA_MISSING"))?;
    let _ = scope(&db, token, &workspace, &persona)?;
    let admission = acquire(token, false)?;
    let principal = scope(&db, token, &workspace, &persona)?;
    let port = VisitorMemoryPort::create(&db, principal, token, &admission)?;
    engine
        .bind_memory_port(Arc::new(port))
        .map_err(|_| error_response(409, "RT1_MEMORY_BIND_DENIED"))?;
    Ok(admission)
}

/// Owner-only administrative metadata. Never returns visitor identifiers or memory text.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryAdminRequest {
    owner_token: String,
}

pub(super) fn owner_admin(request: &mut tiny_http::Request) -> Result<HttpResponse, HttpResponse> {
    let body: MemoryAdminRequest = parse_json(request)?;
    // Check canonical owner authority BEFORE initializing or querying memory DB.
    super::Rt1OwnerController::new()
        .status(&body.owner_token)
        .map_err(|_| error_response(403, "RT1_MEMORY_OWNER_DENIED"))?;
    let aggregate = store()?
        .admin_snapshot()
        .map_err(|_| error_response(503, "RT1_MEMORY_ADMIN_UNAVAILABLE"))?;
    Ok(json_response(
        200,
        &serde_json::json!({
            "active_subjects": aggregate.active_subjects,
            "facts": aggregate.facts,
            "queued_writes": aggregate.queued_writes,
            "expired_facts": aggregate.expired_facts,
            "unreconciled_erasures": aggregate.unreconciled_erasure_requests
        }),
    ))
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
