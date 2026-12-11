//! Authenticated owner budget and representation-rights commands.
use super::{
    OwnerToken, Rt1HttpResult, Rt1OwnerController, error_response, json_response, parse_json,
    public_origin,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerBudget {
    owner_token: String,
    expected_persona_version: u64,
    limit_microunits: u64,
    currency: vpr_policy::tariffs::Currency,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerRightsRevoke {
    owner_token: String,
    expected_persona_version: u64,
    representation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerClaimCorrection {
    owner_token: String,
    expected_persona_version: u64,
    claim_id: String,
    statement: String,
    kind: String,
}

pub(super) fn owner_claims(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerToken = parse_json(request)?;
    let claims = Rt1OwnerController::new()
        .additional_owner_claims(&body.owner_token)
        .map_err(|_| error_response(403, "RT1_OWNER_CLAIMS_DENIED"))?;
    Ok(json_response(200, &claims))
}

pub(super) fn owner_claim_correct(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerClaimCorrection = parse_json(request)?;
    let id = vpr_domain::ClaimId::new(body.claim_id)
        .map_err(|_| error_response(400, "INVALID_INPUT"))?;
    let kind = crate::http_owner_capture::parse_claim_kind(&body.kind)
        .ok_or_else(|| error_response(400, "INVALID_INPUT"))?;
    Rt1OwnerController::new()
        .correct_additional_owner_claim(
            &body.owner_token,
            body.expected_persona_version,
            &id,
            body.statement,
            kind,
        )
        .map_err(|_| error_response(409, "RT1_OWNER_CLAIM_CORRECTION_DENIED"))?;
    Ok(json_response(200, &serde_json::json!({"ok": true})))
}

pub(super) fn owner_budget(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerBudget = parse_json(request)?;
    Rt1OwnerController::new()
        .set_budget_limit(
            &body.owner_token,
            body.expected_persona_version,
            body.limit_microunits,
            body.currency,
        )
        .map_err(|_| error_response(403, "RT1_BUDGET_UPDATE_DENIED"))?;
    Ok(json_response(200, &serde_json::json!({"ok": true})))
}

pub(super) fn owner_rights_revoke(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerRightsRevoke = parse_json(request)?;
    Rt1OwnerController::new()
        .revoke_representation(
            &body.owner_token,
            body.expected_persona_version,
            &body.representation_id,
        )
        .map_err(|_| error_response(403, "RT1_RIGHTS_REVOKE_DENIED"))?;
    Ok(json_response(
        200,
        &serde_json::json!({"ok": true, "remote_stop_confirmed": false}),
    ))
}

pub(super) fn owner_provision(request: &mut tiny_http::Request) -> Rt1HttpResult {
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
pub(super) fn owner_status(request: &mut tiny_http::Request) -> Rt1HttpResult {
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

pub(super) fn owner_revoke(request: &mut tiny_http::Request, unpublish: bool) -> Rt1HttpResult {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerReference {
    owner_token: String,
    expected_persona_version: u64,
    kind: vpr_owner_lab::ReferenceKind,
}

pub(super) fn reference_status(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerToken = parse_json(request)?;
    let references = vpr_owner_lab::Rt1WorkspaceService::new()
        .reference_status(&body.owner_token)
        .map_err(|_| error_response(403, "RT1_REFERENCE_DENIED"))?;
    Ok(json_response(200, &references))
}

pub(super) fn reference_erase(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerReference = parse_json(request)?;
    vpr_owner_lab::Rt1WorkspaceService::new()
        .erase_reference(&body.owner_token, body.expected_persona_version, body.kind)
        .map_err(|_| error_response(403, "RT1_REFERENCE_DENIED"))?;
    Ok(json_response(200, &serde_json::json!({"ok": true})))
}

pub(super) fn reference_retain(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let header = |name| {
        crate::header_value(request, name)
            .map(str::to_owned)
            .ok_or_else(|| error_response(400, "INVALID_INPUT"))
    };
    let token = header("X-VPR-Owner-Token")?;
    let version = header("X-VPR-Persona-Version")?
        .parse::<u64>()
        .map_err(|_| error_response(400, "INVALID_INPUT"))?;
    let kind = match header("X-VPR-Reference-Kind")?.as_str() {
        "voice" => vpr_owner_lab::ReferenceKind::Voice,
        "appearance" => vpr_owner_lab::ReferenceKind::Appearance,
        _ => return Err(error_response(400, "INVALID_INPUT")),
    };
    let media = header("X-VPR-Reference-Media-Type")?;
    if header("X-VPR-Reference-Consent")? != "retain-confirmed" {
        return Err(error_response(403, "CONSENT_REQUIRED"));
    }
    let service = vpr_owner_lab::Rt1WorkspaceService::new();
    service
        .reference_status(&token)
        .map_err(|_| error_response(403, "RT1_REFERENCE_DENIED"))?;
    let payload = crate::http_json::read_body(request, 2 * 1024 * 1024)?;
    let result = service
        .retain_reference(&token, version, kind, media, payload)
        .map_err(|_| error_response(403, "RT1_REFERENCE_DENIED"))?;
    Ok(json_response(201, &result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelPreparation {
    owner_token: String,
    expected_persona_version: u64,
    kind: vpr_owner_lab::ReferenceKind,
    job_id: String,
}

pub(super) fn reference_route(path: &str, request: &mut tiny_http::Request) -> Rt1HttpResult {
    match path {
        "/api/rt1/owner/reference-status" => reference_status(request),
        "/api/rt1/owner/reference-retain" => reference_retain(request),
        "/api/rt1/owner/reference-erase" => reference_erase(request),
        "/api/rt1/owner/reference-queue" => {
            let body: OwnerReference = parse_json(request)?;
            let status = Rt1OwnerController::new()
                .queue_preparation(&body.owner_token, body.expected_persona_version, body.kind)
                .map_err(|_| error_response(403, "RT1_PREPARATION_DENIED"))?;
            Ok(json_response(201, &status))
        }
        "/api/rt1/owner/reference-cancel" => {
            let body: CancelPreparation = parse_json(request)?;
            Rt1OwnerController::new()
                .cancel_preparation(
                    &body.owner_token,
                    body.expected_persona_version,
                    body.kind,
                    &body.job_id,
                )
                .map_err(|_| error_response(403, "RT1_PREPARATION_DENIED"))?;
            Ok(json_response(200, &serde_json::json!({"ok": true})))
        }
        _ => Err(error_response(404, "NOT_FOUND")),
    }
}
