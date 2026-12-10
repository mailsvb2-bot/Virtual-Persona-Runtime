//! Read-only Deepgram Management API reconciliation; no audio or new billable dispatch.
use serde::Deserialize;
use std::io::Read;
use std::time::Duration;
use vpr_policy::{session_budget::ReservationContext, tariffs::Currency};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    owner_id: String,
    persona_id: String,
    persona_version: u64,
    contract_evidence_ref: String,
    project_id: String,
    api_key_id: String,
    management_key_env: String,
}

/// A matching completed request must identify the original operation, model,
/// project and billable key. Unknown/ambiguous results retain the entire reserve.
pub(super) fn confirmed_charge(
    owner: &str,
    operation: &str,
    maximum: u64,
    context: &ReservationContext,
) -> Option<(u64, String)> {
    let (project_id, api_key_id, key) = billing_binding(owner, context)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let url = format!("https://api.deepgram.com/v1/projects/{project_id}/requests");
    let response = client
        .get(url)
        .header("Authorization", format!("Token {key}"))
        .query(&[
            ("accessor", api_key_id.as_str()),
            ("endpoint", "listen"),
            ("limit", "100"),
            ("page", "0"),
        ])
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    let mut raw = Vec::new();
    response.take(1_048_577).read_to_end(&mut raw).ok()?;
    if raw.len() > 1_048_576 {
        return None;
    }
    let result: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let requests = result.get("requests")?.as_array()?;
    // Refuse a truncated page: a duplicate matching request may be hidden.
    if requests.len() >= 100 || result.get("page")?.as_u64()? != 0 {
        return None;
    }
    let mut candidates = requests.iter().filter(|request| {
        request
            .get("path")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|path| matches_path(path, operation, &context.model))
    });
    let request = candidates.next()?;
    if candidates.next().is_some()
        || request.get("project_uuid")?.as_str()? != project_id
        || request.get("api_key_id")?.as_str()? != api_key_id
        || !valid_id(request.get("request_id")?.as_str()?)
    {
        return None;
    }
    let response = request.get("response")?;
    if response.get("code")?.as_u64()? != 200 || response.get("completed")?.as_str()?.is_empty() {
        return None;
    }
    let amount = usd_microunits(response.get("details")?.get("usd")?)?;
    let reference = request.get("request_id")?.as_str()?.to_owned();
    (amount <= maximum).then_some((amount, reference))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn matches_path(path: &str, operation: &str, model: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(&format!("https://api.deepgram.com{path}")) else {
        return false;
    };
    if url.path() != "/v1/listen" {
        return false;
    }
    let mut tags = url.query_pairs().filter(|(name, _)| name == "tag");
    let mut models = url.query_pairs().filter(|(name, _)| name == "model");
    tags.next().is_some_and(|(_, tag)| tag == operation)
        && tags.next().is_none()
        && models.next().is_some_and(|(_, value)| value == model)
        && models.next().is_none()
}

// Use decimal digits, never floating-point multiplication or guessed charges.
// Sub-microunit or scientific-notation values remain unresolved.
fn usd_microunits(value: &serde_json::Value) -> Option<u64> {
    let number = value.as_number()?.to_string();
    let (whole, fraction) = number.split_once('.').unwrap_or((&number, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 6
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.parse::<u64>().ok()?.checked_mul(1_000_000)?;
    let fractional = format!("{fraction:0<6}").parse::<u64>().ok()?;
    whole.checked_add(fractional)
}

pub(super) fn has_binding(owner: &str, context: &ReservationContext) -> bool {
    billing_binding(owner, context).is_some()
}

fn billing_binding(owner: &str, context: &ReservationContext) -> Option<(String, String, String)> {
    if context.provider != "deepgram"
        || context.operation_kind != "stt"
        || context.currency != Currency::USD
    {
        return None;
    }
    let bindings: Vec<Binding> =
        serde_json::from_str(&std::env::var("VPR_RT1_DEEPGRAM_BILLING_BINDINGS").ok()?).ok()?;
    let mut matches = bindings.iter().filter(|binding| {
        binding.owner_id == owner
            && binding.persona_id == context.persona_id
            && binding.persona_version == context.persona_version
            && binding.contract_evidence_ref == context.contract_evidence_ref
    });
    let binding = matches.next()?;
    if matches.next().is_some() || !valid_id(&binding.project_id) || !valid_id(&binding.api_key_id)
    {
        return None;
    }
    Some((
        binding.project_id.clone(),
        binding.api_key_id.clone(),
        std::env::var(&binding.management_key_env).ok()?,
    ))
}
