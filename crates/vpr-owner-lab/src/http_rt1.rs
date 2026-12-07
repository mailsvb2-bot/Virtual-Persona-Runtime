//! Localhost-only RT1 browser entry. Uses the existing owner workspace and
//! visitor conversation, never the owner RT0 engine as a visitor's authority.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};
use serde::Deserialize;
use vpr_owner_lab::{
    OwnerContextState, ProviderBundle, Rt1OwnerController, Rt1RemoteMediaRevocation,
    Rt1VisitorConversation, restore_reviewed_persona_for_visitor,
};

use super::{AppState, HttpResponse, error_response, json_response, parse_json};

#[path = "http_rt1_enrollment.rs"]
mod enrollment;
#[cfg(feature = "rt1-memory-postgres")]
#[path = "http_rt1_memory.rs"]
mod memory;
#[path = "http_rt1_owner_controls.rs"]
mod owner_controls;
#[path = "http_rt1_public_origin.rs"]
mod public_origin;
#[path = "http_rt1_transport.rs"]
mod transport;

pub(super) fn enabled() -> bool {
    std::env::var("VPR_RT1_LOCAL_EXPERIMENT").as_deref() == Ok("true")
}

pub(super) fn static_get_response(path: &str) -> Option<HttpResponse> {
    if !enabled() {
        return None;
    }
    match path {
        "/rt1" => Some(super::static_response(
            include_str!("../ui/rt1.html"),
            "text/html; charset=utf-8",
        )),
        "/rt1/visit" => static_get_response("/rt1"),
        "/rt1.js" => Some(super::static_response(
            include_str!("../ui/rt1.js"),
            super::JS_MIME,
        )),
        "/rt1.css" => Some(super::static_response(
            include_str!("../ui/rt1.css"),
            "text/css; charset=utf-8",
        )),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Rt1HttpState {
    conversations: Mutex<HashMap<String, Arc<Rt1VisitorConversation>>>,
    pending_starts: Mutex<HashSet<String>>,
    // Bounded terminal acknowledgements only; never authorize media or START.
    completed_stops: Mutex<VecDeque<String>>,
    // Retain before CREATE; never hold this lock during provider I/O.
    remote_cleanup: Mutex<HashMap<String, Arc<Rt1RemoteMediaRevocation>>>,
    cleanup_notify: Arc<(Mutex<u64>, Condvar)>,
    transport_writers: Mutex<HashMap<String, vpr_runtime::TcpWriteRevocation>>,
    pending_deliveries: Mutex<HashMap<String, transport::PendingDelivery>>,
}

#[path = "http_rt1_cleanup.rs"]
mod cleanup;
pub(super) use cleanup::spawn_cleanup_reconciler;
#[path = "http_rt1_start.rs"]
pub(crate) mod start;
#[path = "http_rt1_start_errors.rs"]
mod startup_errors;
#[path = "http_rt1_verified_worker.rs"]
mod verified_worker;
use start::visitor_start;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitorStart {
    visitor_token: String,
    consent: bool,
    #[serde(default)]
    memory_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitorSession {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitorAnswer {
    session_id: String,
    sdp: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitorVoice {
    session_id: String,
    pcm: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitorText {
    session_id: String,
    text: String,
}

// S16LE mono/16 kHz, 30s maximum. JSON arrays require up to four ASCII
// bytes per PCM byte. Only the explicitly local, authenticated RT1 route
// accepts this larger request; ordinary owner endpoints keep 128 KiB.
const MAX_RT1_VOICE_BYTES: usize = 16_000 * 2 * 30;
const MAX_RT1_VOICE_JSON_BODY: u64 = (MAX_RT1_VOICE_BYTES * 4 + 4096) as u64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VisitorIce {
    session_id: String,
    candidate: Option<String>,
    sdp_mid: Option<String>,
    sdp_mline_index: Option<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerToken {
    owner_token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerPublish {
    owner_token: String,
    expected_persona_version: u64,
}

/// Visitor text/voice retains its egress permit through the HTTP write.
pub(super) struct Rt1RoutedResponse {
    pub response: HttpResponse,
    pub delivery: Option<Arc<Rt1VisitorConversation>>,
}

/// Never present an unverified dual-track STOP as a routine browser denial.
/// Reuses only the existing remote media worker and cleanup coordinator.
fn delivery_denied_after_revoke(remote_stop_path: bool, stop_confirmed: bool) -> HttpResponse {
    if !remote_stop_path {
        return error_response(502, "RT1_REMOTE_VIDEO_STOP_UNCONFIRMED");
    }
    if !stop_confirmed {
        return error_response(502, "RT1_REMOTE_MEDIA_STOP_UNCONFIRMED");
    }
    error_response(409, "RT1_VISITOR_DELIVERY_DENIED")
}

fn guarded_reply(
    result: Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse>,
) -> Rt1RoutedResponse {
    match result {
        Ok((response, conversation)) => Rt1RoutedResponse {
            response,
            delivery: Some(conversation),
        },
        Err(response) => Rt1RoutedResponse {
            response,
            delivery: None,
        },
    }
}

pub(super) fn respond_post(request: tiny_http::Request, state: &Arc<AppState>) {
    transport::respond_post(request, state);
}

pub(super) fn route_post(
    path: &str,
    request: &mut tiny_http::Request,
    state: &Arc<AppState>,
) -> Option<Rt1RoutedResponse> {
    if let Some(reason) = transport::blocked_visitor_route(path) {
        return Some(guarded_reply(Err(error_response(503, reason))));
    }
    #[cfg(feature = "rt1-memory-postgres")]
    if let Some(response) = memory::route(path, request, state) {
        return Some(response);
    }
    if path == "/api/rt1/visitor/start" {
        return Some(guarded_reply(visitor_start(request, state)));
    }
    if path == "/api/rt1/visitor/text" {
        return Some(guarded_reply(visitor_text(request, state)));
    }
    if path == "/api/rt1/visitor/voice" {
        return Some(guarded_reply(visitor_voice(request, state)));
    }
    if path == "/api/rt1/visitor/answer" {
        return Some(guarded_reply(visitor_answer(request, state)));
    }
    if path == "/api/rt1/visitor/ice" {
        return Some(guarded_reply(visitor_ice(request, state)));
    }
    if let Some(action) = path.strip_prefix("/api/rt1/owner/register/") {
        if let Some(result) = enrollment::route(action, request) {
            return Some(Rt1RoutedResponse {
                response: result.unwrap_or_else(|error| error),
                delivery: None,
            });
        }
    }
    let result = match path {
        "/api/rt1/owner/status" => owner_status(request),
        "/api/rt1/owner/budget" => owner_controls::owner_budget(request),
        "/api/rt1/owner/rights/revoke" => owner_controls::owner_rights_revoke(request),
        "/api/rt1/owner/provision" => owner_provision(request),
        "/api/rt1/owner/publish" => owner_publish(request, state),
        "/api/rt1/owner/pause" => owner_revoke(request, false),
        "/api/rt1/owner/unpublish" => owner_revoke(request, true),
        "/api/rt1/visitor/interrupt" => visitor_interrupt(request, state),
        "/api/rt1/visitor/status" => visitor_status(request, state),
        "/api/rt1/visitor/close" => visitor_close(request, state),
        _ => return None,
    };
    Some(Rt1RoutedResponse {
        response: result.unwrap_or_else(|response| response),
        delivery: None,
    })
}

type Rt1HttpResult = Result<HttpResponse, HttpResponse>;

fn owner_provision(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let _: serde_json::Value = parse_json(request)?;
    let (owner_id, owner_token) = Rt1OwnerController::new()
        .provision_owner()
        .map_err(|_| error_response(409, "RT1_OWNER_PROVISION_DENIED"))?;
    Ok(json_response(
        200,
        &serde_json::json!({
            "owner_id": owner_id,
            "owner_token": owner_token,
        }),
    ))
}

/// Authenticated canonical owner status; never returns a visitor bearer.
fn owner_status(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerToken = parse_json(request)?;
    let status = Rt1OwnerController::new()
        .status(&body.owner_token)
        .map_err(|_| error_response(403, "RT1_OWNER_STATUS_DENIED"))?;
    // The server controls the public origin; it never trusts the browser.
    let public_origin = public_origin::configured()
        .map_err(|()| error_response(503, "RT1_PUBLIC_VISITOR_ORIGIN_INVALID"))?;
    let mut snapshot =
        serde_json::to_value(status).map_err(|_| error_response(500, "INTERNAL_ERROR"))?;
    snapshot["public_visitor_origin"] = serde_json::json!(public_origin);
    Ok(json_response(200, &snapshot))
}

fn owner_publish(request: &mut tiny_http::Request, state: &AppState) -> Rt1HttpResult {
    let body: OwnerPublish = parse_json(request)?;
    public_origin::publication_qualification()
        .map_err(startup_errors::publication_error_response)?;
    let (owner, scoped) =
        start::validate_owner_publication(&body.owner_token, body.expected_persona_version)?;
    let readiness = || -> Result<(), String> {
        public_origin::publication_qualification().map_err(str::to_owned)?;
        if let Some(scoped) = scoped.as_ref() {
            return start::publication_scoped_owner_ready(&owner, scoped);
        }
        let engine = state.engine.lock().map_err(|_| "RT1_ENGINE_UNAVAILABLE")?;
        let status = engine.status();
        let binding = engine.reviewed_persona_binding();
        if !binding.is_some_and(|(persona_id, version)| {
            persona_id == owner.persona_id && version == owner.persona_version
        }) {
            return Err("RT1_OWNER_ENGINE_PERSONA_MISMATCH".into());
        }
        drop(engine);
        if !status.egress_enabled || status.owner_context_state != OwnerContextState::Reviewed {
            return Err("RT1_REVIEWED_PERSONA_AND_EGRESS_REQUIRED".into());
        }
        let endpoint = std::env::var("RT1_WORKER_ENDPOINT").ok();
        let token = std::env::var("RT1_WORKER_TOKEN").ok();
        start::publication_media_transport_ready(
            verified_worker::selected(),
            std::env::var("VPR_RT1_DIAGNOSTIC_RTP").as_deref() == Ok("true"),
            endpoint.as_deref(),
            token.as_deref(),
        )
        .map_err(str::to_owned)?;
        start::publication_voice_provider_ready().map_err(str::to_owned)
    };
    let visitor_token = Rt1OwnerController::new()
        .publish(&body.owner_token, body.expected_persona_version, readiness)
        .map_err(|reason| startup_errors::publication_error_response(&reason))?;
    Ok(json_response(
        200,
        &serde_json::json!({"visitor_token": visitor_token}),
    ))
}

fn owner_revoke(request: &mut tiny_http::Request, unpublish: bool) -> Rt1HttpResult {
    let body: OwnerToken = parse_json(request)?;
    let controller = Rt1OwnerController::new();
    if unpublish {
        controller.unpublish(&body.owner_token)
    } else {
        controller.pause(&body.owner_token)
    }
    .map_err(|_| error_response(403, "RT1_OWNER_ACTION_DENIED"))?;
    // Publication revoke alone is not an authenticated remote STOP receipt.
    Ok(json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "publication_revoked": true,
            "remote_stop_confirmed": false,
        }),
    ))
}

#[derive(Debug, PartialEq, Eq)]
enum RegistrationFailure {
    Collision,
    Revoked,
}

/// Publish a registration before its final authority check, but release the
/// registry lock before that check can trigger a slow authenticated STOP.
/// A revoked registration remains quarantined until remote STOP is proven:
/// removing it here would discard the only HTTP retry handle.
fn register_visitor<T>(
    sessions: &Mutex<HashMap<String, Arc<T>>>,
    session_id: &str,
    conversation: &Arc<T>,
    active_now: impl FnOnce(&T) -> bool,
) -> Result<(), RegistrationFailure> {
    {
        let mut active = sessions.lock();
        match active.entry(session_id.to_owned()) {
            std::collections::hash_map::Entry::Occupied(_) => {
                return Err(RegistrationFailure::Collision);
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(Arc::clone(conversation));
            }
        }
    }
    if !active_now(conversation.as_ref()) {
        return Err(RegistrationFailure::Revoked);
    }
    Ok(())
}

/// Never discard a quarantined registration on a failed STOP or on a local
/// transport close that lacks independent remote audio/video sender receipts.
/// Identity comparison prevents a late STOP from removing a newer session.
fn finalize_registered_stop<T>(
    sessions: &Mutex<HashMap<String, Arc<T>>>,
    session_id: &str,
    conversation: &Arc<T>,
    stop: Result<(), String>,
    remote_video_receipt_path: bool,
) -> Result<(), String> {
    stop?;
    if !remote_video_receipt_path {
        return Err("RT1_REMOTE_VIDEO_STOP_UNCONFIRMED".into());
    }
    let mut active = sessions.lock();
    if active
        .get(session_id)
        .is_some_and(|current| Arc::ptr_eq(current, conversation))
    {
        active.remove(session_id);
    }
    Ok(())
}

/// A START holds this reservation until registration or failure. The drop
/// guard never certifies remote STOP and cannot clear a durable cleanup handle.
struct PendingStart<'a> {
    pending: &'a Mutex<HashSet<String>>,
    id: String,
}

impl Drop for PendingStart<'_> {
    fn drop(&mut self) {
        self.pending.lock().remove(&self.id);
    }
}

fn reserve_start(state: &Rt1HttpState, id: String) -> Option<PendingStart<'_>> {
    // A pending ID, an active/retryable visitor, or a durable unresolved
    // remote STOP target must never be handed to a second provider CREATE.
    // Hold pending across both checks so concurrent START cannot pass twice.
    let mut pending = state.pending_starts.lock();
    if pending.contains(&id)
        || state.conversations.lock().contains_key(&id)
        || state.remote_cleanup.lock().contains_key(&id)
        || state.completed_stop(&id)
    {
        return None;
    }
    pending.insert(id.clone());
    Some(PendingStart {
        pending: &state.pending_starts,
        id,
    })
}

/// Allocate the HTTP retry identity before any remote CREATE. Entropy failure
/// must never strand an already-started provider without a STOP lookup key.
fn new_visitor_session_id() -> Result<String, HttpResponse> {
    let mut raw = [0_u8; 32];
    getrandom::fill(&mut raw)
        .map_err(|_| error_response(503, "RT1_SESSION_ENTROPY_UNAVAILABLE"))?;
    let mut session_id = String::with_capacity(64);
    for byte in raw {
        session_id.push(char::from(super::HEX[usize::from(byte >> 4)]));
        session_id.push(char::from(super::HEX[usize::from(byte & 0x0f)]));
    }
    Ok(session_id)
}

fn lookup(state: &AppState, session_id: &str) -> Rt1HttpResultConversation {
    state
        .rt1
        .conversations
        .lock()
        .get(session_id)
        .cloned()
        .ok_or_else(|| error_response(404, "RT1_VISITOR_SESSION_NOT_FOUND"))
}

type Rt1HttpResultConversation = Result<Arc<Rt1VisitorConversation>, HttpResponse>;

fn visitor_answer(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse> {
    let body: VisitorAnswer = parse_json(request)?;
    let conversation = lookup(state, &body.session_id)?;
    conversation.submit_answer(&body.sdp).map_err(|code| {
        if code == "RT1_REMOTE_MEDIA_STOP_UNCONFIRMED" {
            error_response(502, "RT1_REMOTE_MEDIA_STOP_UNCONFIRMED")
        } else {
            error_response(409, "RT1_VISITOR_ANSWER_DENIED")
        }
    })?;
    Ok((
        json_response(200, &serde_json::json!({"ok": true})),
        conversation,
    ))
}

fn visitor_ice(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse> {
    let body: VisitorIce = parse_json(request)?;
    if body
        .candidate
        .as_ref()
        .is_some_and(|value| value.len() > 4096)
        || body.sdp_mid.as_ref().is_some_and(|value| value.len() > 256)
    {
        return Err(error_response(400, "RT1_INVALID_ICE_CANDIDATE"));
    }
    let conversation = lookup(state, &body.session_id)?;
    conversation
        .submit_ice(vpr_integration::WebRtcIceCandidate {
            candidate: body.candidate,
            sdp_mid: body.sdp_mid,
            sdp_mline_index: body.sdp_mline_index,
        })
        .map_err(|_| error_response(409, "RT1_VISITOR_ICE_DENIED"))?;
    Ok((
        json_response(200, &serde_json::json!({"ok": true})),
        conversation,
    ))
}

// Canonical visitor permit; no public RT1 provider egress.
fn visitor_text(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse> {
    let body: VisitorText = parse_json(request)?;
    if body.text.trim().is_empty() || body.text.len() > 8192 {
        return Err(error_response(400, "RT1_INVALID_VISITOR_TEXT"));
    }
    let conversation = lookup(state, &body.session_id)?;
    let result = conversation
        .text_turn(&body.text)
        .map_err(|reason| startup_errors::turn_error_response(&reason, false))?;
    // A revoked session may not receive a buffered LLM result even when
    // the provider returns after authority was withdrawn.
    if !conversation.is_active() {
        return Err(error_response(409, "RT1_VISITOR_TEXT_DENIED"));
    }
    Ok((json_response(200, &result), conversation))
}

fn visitor_voice(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<(HttpResponse, Arc<Rt1VisitorConversation>), HttpResponse> {
    if !super::is_json(request) {
        return Err(error_response(415, "JSON_REQUIRED"));
    }
    let raw = super::read_body(request, MAX_RT1_VOICE_JSON_BODY)?;
    let body: VisitorVoice =
        serde_json::from_slice(&raw).map_err(|_| error_response(400, "INVALID_INPUT"))?;
    if body.pcm.is_empty() || body.pcm.len() > MAX_RT1_VOICE_BYTES || body.pcm.len() % 2 != 0 {
        return Err(error_response(400, "RT1_INVALID_MICROPHONE_AUDIO"));
    }
    let conversation = lookup(state, &body.session_id)?;
    // Use the canonical pull-stream engine: STT/LLM/TTS phrases are
    // delivered incrementally through the verified worker's authenticated
    // PCM sender, not through browser-controlled speech commands.
    let result = conversation
        .voice_turn_streaming(body.pcm)
        .map_err(|reason| startup_errors::turn_error_response(&reason, true))?;
    if !conversation.is_active() {
        return Err(error_response(409, "RT1_VISITOR_VOICE_DENIED"));
    }
    Ok((json_response(200, &result), conversation))
}

fn visitor_interrupt(request: &mut tiny_http::Request, state: &AppState) -> Rt1HttpResult {
    let body: VisitorSession = parse_json(request)?;
    let conversation = lookup(state, &body.session_id)?;
    conversation.interrupt_turn().map_err(|code| {
        if code == "RT1_VISITOR_INTERRUPT_STOP_UNCONFIRMED" {
            error_response(502, "RT1_VISITOR_INTERRUPT_STOP_UNCONFIRMED")
        } else {
            error_response(409, "RT1_VISITOR_INTERRUPT_DENIED")
        }
    })?;
    // Only the worker's authenticated BOTH-track receipt may confirm video.
    Ok(json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "remote_video_stop_confirmed": conversation.remote_media_stop_confirmed(),
        }),
    ))
}

impl Rt1HttpState {
    fn remember_completed_stop(&self, id: &str) {
        let mut completed = self.completed_stops.lock();
        if !completed.iter().any(|entry| entry == id) {
            if completed.len() >= 256 {
                completed.pop_front();
            }
            completed.push_back(id.to_owned());
        }
    }

    fn completed_stop(&self, id: &str) -> bool {
        self.completed_stops.lock().iter().any(|entry| entry == id)
    }
}

fn completed_stop_response() -> HttpResponse {
    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "active": false,
            "local_stop_confirmed": true,
            "remote_stop_confirmed": true,
            "remote_video_stop_confirmed": true,
        }),
    )
}

fn visitor_status(request: &mut tiny_http::Request, state: &AppState) -> Rt1HttpResult {
    let body: VisitorSession = parse_json(request)?;
    let c = match lookup(state, &body.session_id) {
        Ok(conversation) => conversation,
        Err(_) if state.rt1.completed_stop(&body.session_id) => {
            return Ok(completed_stop_response());
        }
        Err(error) => return Err(error),
    };
    // Only an authenticated dual-track worker receipt can confirm remote STOP.
    let stopped = c.remote_media_stop_confirmed();
    let status = serde_json::json!({
        "active": c.is_active(), "remote_stop_confirmed": stopped,
        "remote_video_stop_confirmed": stopped,
    });
    Ok(json_response(200, &status))
}

fn visitor_close(request: &mut tiny_http::Request, state: &AppState) -> Rt1HttpResult {
    let body: VisitorSession = parse_json(request)?;
    // Do not erase a session until an actual remote STOP is confirmed.
    // Keep it for a retry if the network is unreachable.
    let conversation = match lookup(state, &body.session_id) {
        Ok(conversation) => conversation,
        Err(_) if state.rt1.completed_stop(&body.session_id) => {
            return Ok(completed_stop_response());
        }
        Err(error) => return Err(error),
    };
    let remote_stop_confirmed = conversation.has_remote_video_stop_receipt_path();
    let stop = conversation.close();
    if stop.is_ok() && conversation.remote_media_stop_confirmed() {
        state.rt1.remember_completed_stop(&body.session_id);
    }
    // The legacy D-ID DELETE and private Echo disconnect are not independent
    // evidence that BOTH remote RTP senders (audio and video) terminated.
    // Preserve the retry handle until the durable worker confirms both.
    finalize_registered_stop(
        &state.rt1.conversations,
        &body.session_id,
        &conversation,
        stop,
        remote_stop_confirmed,
    )
    .map_err(|code| {
        if code == "RT1_REMOTE_VIDEO_STOP_UNCONFIRMED" {
            error_response(502, "RT1_REMOTE_VIDEO_STOP_UNCONFIRMED")
        } else {
            error_response(502, "RT1_REMOTE_STOP_UNCONFIRMED")
        }
    })?;
    Ok(json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "local_stop_confirmed": true,
            "remote_stop_confirmed": remote_stop_confirmed,
            "remote_video_stop_confirmed": remote_stop_confirmed,
        }),
    ))
}

#[cfg(test)]
#[path = "http_rt1_registration_tests.rs"]
mod registration_tests;
