//! Owner-only experimental H3 preview, not a visitor publishing route.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io::Read, sync::atomic::Ordering};
use vpr_owner_lab::OwnerLabEngine;
use vpr_provider_local_open_source::h3_clip::H3Clip;

use super::{
    AppState, HttpResponse, error_response, http_evidence, lab_error_response, parse_json,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    persona_id: String,
    persona_version: u64,
    representation: String,
    endpoint: String,
    workflow_path: String,
    workflow_sha256: String,
    job_journal_path: std::path::PathBuf,
    output_directory: std::path::PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    pcm: Option<Vec<u8>>,
    #[serde(default = "default_engine")]
    engine: String,
    consent: bool,
    #[serde(default)]
    dialogue: bool,
}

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

fn default_engine() -> String {
    "h3".to_owned()
}

fn binding(engine: &OwnerLabEngine) -> Option<Binding> {
    let config: Binding =
        serde_json::from_str(&std::env::var("VPR_H3_OWNER_PREVIEW").ok()?).ok()?;
    (engine.reviewed_persona_binding() == Some((&config.persona_id, config.persona_version)))
        .then_some(config)
}

fn verified_avatar_quote(
    config: &Binding,
    descriptor: &vpr_integration::ProviderDescriptor,
) -> Option<serde_json::Value> {
    use vpr_owner_lab::VerifiedProviderPricing;
    use vpr_runtime::ProviderOperation;
    let bearer = std::env::var("VPR_H3_ACCOUNTING_VISITOR_TOKEN").ok()?;
    let workspace = vpr_owner_lab::Rt1WorkspaceService::new();
    let owner = workspace.owner_binding_for_visitor(&bearer).ok()?;
    if owner.persona_id != config.persona_id || owner.persona_version != config.persona_version {
        return None;
    }
    let pricing = super::http_rt1::start::pricing::ServerPricing::load(
        &owner,
        "00000000000000000000000000000000",
    )
    .ok()?;
    let quote = pricing.quote(ProviderOperation::Avatar, descriptor).ok()?;
    Some(serde_json::json!({
        "maximum_charge_microunits": quote.maximum_charge,
        "currency": quote.currency,
        "scope": "avatar_operation_only",
    }))
}

pub(super) fn status(engine: &OwnerLabEngine) -> serde_json::Value {
    serde_json::json!({
        "configured": binding(engine).is_some(),
        "mode": "owner_preview",
        "typed_dialogue": binding(engine).is_some(),
        "engines": if binding(engine).is_some() { vec!["h3"] } else { vec![] },
        "realtime": false,
        "provider_ready_verified": false,
        "quote": binding(engine).as_ref().and_then(|config| {
            verified_avatar_quote(config, &vpr_integration::ProviderDescriptor {
                provider: "minimax-h3-comfyui".to_owned(),
                model: "h3-ref2va".to_owned(),
                representation: Some(config.representation.clone()),
            })
        }),
        "realtime_quote": binding(engine).as_ref().and_then(|config| {
            verified_avatar_quote(config, &engine.realtime_avatar_descriptor())
        }),
    })
}

// A leftover durable GPU hold is an unresolved STOP.
pub(super) fn gpu_stop_confirmed() -> bool {
    let Ok(raw) = std::env::var("VPR_H3_OWNER_PREVIEW") else {
        return true;
    };
    let Ok(config) = serde_json::from_str::<Binding>(&raw) else {
        return false;
    };
    std::fs::symlink_metadata(config.job_journal_path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn new_job_id() -> Result<String, HttpResponse> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| error_response(500, "H3_ENTROPY_UNAVAILABLE"))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn provider(config: &Binding, job_id: String) -> Result<H3Clip, HttpResponse> {
    let unavailable = || error_response(503, "H3_WORKFLOW_UNAVAILABLE");
    let file = std::fs::File::open(&config.workflow_path).map_err(|_| unavailable())?;
    let mut bytes = Vec::new();
    file.take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() > 1_048_576 {
        return Err(unavailable());
    }
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(&bytes) {
        digest.push(char::from(super::HEX[usize::from(byte >> 4)]));
        digest.push(char::from(super::HEX[usize::from(byte & 0x0f)]));
    }
    if config.workflow_sha256 != digest {
        return Err(error_response(403, "H3_WORKFLOW_DIGEST_MISMATCH"));
    }
    let graph = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    H3Clip::new(
        &config.endpoint,
        graph,
        config.representation.clone(),
        job_id,
        config.job_journal_path.clone(),
        config.output_directory.clone(),
    )
    .map_err(|_| unavailable())
}

pub(super) fn preview(
    request: &mut tiny_http::Request,
    state: &AppState,
) -> Result<HttpResponse, HttpResponse> {
    let sequence = http_evidence::require_active_voice_session(request, state)?;
    let body: Preview = parse_json(request)?;
    if !body.consent
        || body.engine != "h3"
        || body.prompt.chars().count() > 2_000
        || match &body.pcm {
            Some(pcm) => {
                !body.dialogue
                    || !body.prompt.is_empty()
                    || pcm.is_empty()
                    || pcm.len() > 960_000
                    || pcm.len() % 2 != 0
            }
            None => body.prompt.trim().is_empty(),
        }
    {
        return Err(error_response(400, "H3_PREVIEW_INPUT_DENIED"));
    }
    if state
        .voice_busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(error_response(409, "INVALID_STATE_TRANSITION"));
    }
    let mut busy =
        http_evidence::VoiceBusyGuard::new(&state.voice_busy, &state.voice_cancel_requested);
    let mut engine = state
        .engine
        .lock()
        .map_err(|_| error_response(500, "INTERNAL_ERROR"))?;
    http_evidence::require_voice_session_sequence(state, sequence)?;
    super::http_session::reject_if_session_ending(state)?;
    if engine.status().avatar_open {
        return Err(error_response(409, "CLOSE_PREVIOUS_AVATAR_FIRST"));
    }
    let config =
        binding(&engine).ok_or_else(|| error_response(403, "H3_OWNER_BINDING_REQUIRED"))?;
    let job_id = new_job_id()?;
    let operation = job_id.replace('-', "");
    // Operator-only scoped credential; never accepted from the browser.
    let bearer = std::env::var("VPR_H3_ACCOUNTING_VISITOR_TOKEN")
        .map_err(|_| error_response(403, "H3_ACCOUNTING_REQUIRED"))?;
    let workspace = std::sync::Arc::new(vpr_owner_lab::Rt1WorkspaceService::new());
    let owner = workspace
        .owner_binding_for_visitor(&bearer)
        .map_err(|_| error_response(403, "H3_ACCOUNTING_REQUIRED"))?;
    if owner.persona_id != config.persona_id || owner.persona_version != config.persona_version {
        return Err(error_response(403, "H3_ACCOUNTING_IDENTITY_MISMATCH"));
    }
    let pricing = super::http_rt1::start::pricing::ServerPricing::load(&owner, &operation)
        .map_err(|_| error_response(403, "H3_ACCOUNTING_REQUIRED"))?;
    let accounting = workspace
        .provider_accounting(bearer, std::sync::Arc::new(pricing))
        .map_err(|_| error_response(403, "H3_ACCOUNTING_REQUIRED"))?;
    let provider = provider(&config, job_id)?;
    let register = |handle: vpr_runtime::TurnInterruptHandle| {
        *state.active_voice_interrupt.lock() = Some(handle.clone());
        if state.voice_cancel_requested.load(Ordering::Acquire) {
            let _ = handle.interrupt();
        }
    };
    let identity = (config.persona_id.as_str(), config.persona_version);
    let question = match body.pcm {
        Some(pcm) => engine.native_clip_transcribe(identity, pcm, register),
        None => Ok(body.prompt),
    };
    let generated = question.and_then(|question| {
        if body.dialogue {
            engine.native_clip_dialogue(
                &provider,
                (&config.persona_id, config.persona_version),
                &question,
                accounting.as_ref(),
                register,
            )
        } else {
            engine.native_clip_preview(
                &provider,
                &config.persona_id,
                config.persona_version,
                &question,
                accounting.as_ref(),
                register,
            )
        }
    });
    *state.active_voice_interrupt.lock() = None;
    let _revocation = state.session_revocation.lock();
    let current = http_evidence::require_voice_session_sequence(state, sequence);
    let cancelled = state.voice_cancel_requested.load(Ordering::Acquire);
    busy.release();
    current?;
    if cancelled {
        return Err(error_response(409, "TURN_CANCELLED"));
    }
    let clip = generated.map_err(|error| lab_error_response(&error))?;
    Ok(super::response(200, clip.mp4, "video/mp4"))
}
