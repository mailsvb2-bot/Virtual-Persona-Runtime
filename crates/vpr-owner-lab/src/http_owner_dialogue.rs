use serde::Deserialize;
use std::sync::atomic::Ordering;

use super::{AppState, HttpResponse, error_response, lab_error_response, parse_json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DialogueSettings {
    retention_days: u16,
    erase: bool,
}

pub(super) fn dialogue_settings(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<HttpResponse, HttpResponse> {
    let body: DialogueSettings = parse_json(request)?;
    if state.voice_busy.load(Ordering::Acquire) {
        return Err(error_response(409, "INVALID_STATE_TRANSITION"));
    }
    let mut engine = state
        .engine
        .lock()
        .map_err(|_| error_response(500, "INTERNAL_ERROR"))?;
    engine
        .configure_owner_dialogue(body.retention_days, body.erase)
        .map_err(|error| lab_error_response(&error))?;
    Ok(super::json_response(200, &serde_json::json!({"ok": true})))
}
