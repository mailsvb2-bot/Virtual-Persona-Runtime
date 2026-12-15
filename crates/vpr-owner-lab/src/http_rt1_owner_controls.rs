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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerClaimAddition {
    owner_token: String,
    expected_persona_version: u64,
    statement: String,
    kind: String,
    owner_confirmed: bool,
}

pub(super) fn owner_claim_add(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerClaimAddition = parse_json(request)?;
    if !body.owner_confirmed {
        return Err(error_response(403, "CONSENT_REQUIRED"));
    }
    let kind = crate::http_owner_capture::parse_claim_kind(&body.kind)
        .ok_or_else(|| error_response(400, "INVALID_INPUT"))?;
    Rt1OwnerController::new()
        .add_additional_owner_claim(
            &body.owner_token,
            body.expected_persona_version,
            body.statement,
            kind,
        )
        .map_err(|_| error_response(409, "RT1_OWNER_CLAIM_ADDITION_DENIED"))?;
    Ok(json_response(201, &serde_json::json!({"ok": true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerClaimVisibility {
    owner_token: String,
    expected_persona_version: u64,
    claim_id: String,
    owner_confirmed: bool,
}

pub(super) fn owner_claim_visibility(
    request: &mut tiny_http::Request,
    delete: bool,
) -> Rt1HttpResult {
    let body: OwnerClaimVisibility = parse_json(request)?;
    if !body.owner_confirmed {
        return Err(error_response(403, "CONSENT_REQUIRED"));
    }
    let id = vpr_domain::ClaimId::new(body.claim_id)
        .map_err(|_| error_response(400, "INVALID_INPUT"))?;
    Rt1OwnerController::new()
        .change_additional_owner_claim_visibility(
            &body.owner_token,
            body.expected_persona_version,
            &id,
            delete,
        )
        .map_err(|_| error_response(409, "RT1_OWNER_CLAIM_VISIBILITY_DENIED"))?;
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

pub(super) fn preparation_queue(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerReference = parse_json(request)?;
    let status = Rt1OwnerController::new()
        .queue_preparation(&body.owner_token, body.expected_persona_version, body.kind)
        .map_err(|_| error_response(403, "RT1_PREPARATION_DENIED"))?;
    Ok(json_response(201, &status))
}

pub(super) fn preparation_cancel(request: &mut tiny_http::Request) -> Rt1HttpResult {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerPreparationQuote {
    owner_token: String,
    expected_persona_version: u64,
    job_id: String,
    reference_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerPreparationStart {
    owner_token: String,
    expected_persona_version: u64,
    job_id: String,
    reference_sha256: String,
    accepted_provider: String,
    accepted_model: String,
    accepted_configuration_sha256: [u8; 32],
    accepted_maximum_charge: u64,
    accepted_currency: vpr_policy::tariffs::Currency,
    accepted_contract_evidence_ref: String,
    biometric_egress_confirmed: bool,
}

type OwnerPreparationTerms = (
    vpr_integration::PreparationBinding,
    vpr_integration::ProviderDescriptor,
    vpr_owner_lab::VerifiedProviderQuote,
    String,
);

fn preparation_terms(
    request: &OwnerPreparationQuote,
) -> Result<OwnerPreparationTerms, super::HttpResponse> {
    let deny = || error_response(403, "RT1_PREPARATION_DENIED");
    let service = vpr_owner_lab::Rt1WorkspaceService::new();
    let status = service
        .owner_status(&request.owner_token)
        .map_err(|_| deny())?;
    let (binding, provider) = service
        .scoped_preparation_binding(
            &request.owner_token,
            request.expected_persona_version,
            &request.job_id,
            &request.reference_sha256,
        )
        .map_err(|_| deny())?;
    let owner = vpr_owner_lab::VisitorOwnerBinding {
        owner_id: status.owner_id,
        persona_id: status.persona_id,
        persona_version: status.persona_version,
        is_primary: false,
    };
    let pricing =
        super::start::pricing::ServerPricing::load(&owner, &request.job_id).map_err(|_| deny())?;
    let (quote, evidence) = pricing
        .preparation_quote(&provider, binding.is_voice())
        .map_err(|_| deny())?;
    Ok((binding, provider, quote, evidence))
}

pub(super) fn preparation_quote(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerPreparationQuote = parse_json(request)?;
    let (binding, provider, quote, evidence) = preparation_terms(&body)?;
    Ok(json_response(
        200,
        &serde_json::json!({
            "provider": provider.provider,
            "model": provider.model,
            "configuration_sha256": binding.configuration_sha256,
            "maximum_charge": quote.maximum_charge,
            "currency": quote.currency,
            "contract_evidence_ref": evidence,
            "job_id": body.job_id,
            "reference_sha256": body.reference_sha256,
        }),
    ))
}

pub(super) fn preparation_start(request: &mut tiny_http::Request) -> Rt1HttpResult {
    let body: OwnerPreparationStart = parse_json(request)?;
    if !body.biometric_egress_confirmed {
        return Err(error_response(403, "CONSENT_REQUIRED"));
    }
    let identity = OwnerPreparationQuote {
        owner_token: body.owner_token,
        expected_persona_version: body.expected_persona_version,
        job_id: body.job_id,
        reference_sha256: body.reference_sha256,
    };
    let (binding, provider, quote, evidence) = preparation_terms(&identity)?;
    if body.accepted_provider != provider.provider
        || body.accepted_model != provider.model
        || body.accepted_configuration_sha256 != binding.configuration_sha256
        || body.accepted_maximum_charge != quote.maximum_charge
        || body.accepted_currency != quote.currency
        || body.accepted_contract_evidence_ref != evidence
    {
        return Err(error_response(409, "RT1_PREPARATION_QUOTE_CHANGED"));
    }
    let admission = vpr_owner_lab::PreparationAdmission {
        binding,
        provider,
        consent: vpr_policy::ConsentState::Granted,
        provider_policy_allows: true,
        local_only_required: false,
        maximum_charge: quote.maximum_charge,
        currency: quote.currency,
        contract_evidence_ref: evidence,
    };
    vpr_owner_lab::Rt1WorkspaceService::new()
        .execute_scoped_preparation(&identity.owner_token, &admission)
        .map_err(|_| error_response(409, "RT1_PREPARATION_START_UNCONFIRMED"))?;
    Ok(json_response(202, &serde_json::json!({"ok": true})))
}
