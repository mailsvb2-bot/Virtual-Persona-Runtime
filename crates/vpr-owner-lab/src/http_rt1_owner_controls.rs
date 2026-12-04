//! Authenticated owner budget and representation-rights commands.
use super::{Rt1HttpResult, Rt1OwnerController, error_response, json_response, parse_json};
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
