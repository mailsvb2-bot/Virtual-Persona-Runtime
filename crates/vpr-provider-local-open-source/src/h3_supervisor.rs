//! Optional dedicated Linux GPU process control; never treats HTTP STOP as OS evidence.
use super::{H3Clip, MAX_JSON, ProviderError, invalid, unavailable};
use serde_json::{Value, json};
use std::time::Duration;
use vpr_integration::{build_direct_provider_http_client, read_bounded_provider_body};

impl H3Clip {
    pub(super) fn supervisor_command(
        &self,
        command: &str,
        duration: Duration,
    ) -> Result<(), ProviderError> {
        supervisor_command(&self.job_id, command, duration)
    }
}

/// Recover only the exact job still held by the dedicated supervisor journal.
/// # Errors
/// Denies missing or mismatched journal, credentials or STOP evidence.
pub fn recover_h3_job_stop(job_id: &str) -> Result<(), ProviderError> {
    if !super::valid_job_id(job_id) {
        return Err(invalid());
    }
    supervisor_command(job_id, "recover", Duration::ZERO)
}

fn supervisor_command(
    job_id: &str,
    command: &str,
    duration: Duration,
) -> Result<(), ProviderError> {
    let endpoint = std::env::var("VPR_H3_SUPERVISOR_ENDPOINT").map_err(|_| unavailable())?;
    let token = std::env::var("VPR_H3_SUPERVISOR_TOKEN").map_err(|_| unavailable())?;
    let url = reqwest::Url::parse(&endpoint).map_err(|_| invalid())?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || token.len() < 32
    {
        return Err(invalid());
    }
    let client =
        build_direct_provider_http_client(Duration::from_secs(30)).map_err(|_| unavailable())?;
    let response = client
        .post(url.join(command).map_err(|_| invalid())?)
        .bearer_auth(token)
        .json(&json!({
            "job_id": job_id,
            "maximum_millis": duration.as_millis(),
        }))
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|_| unavailable())?;
    let raw = read_bounded_provider_body(response, MAX_JSON, None)?;
    let result: Value = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    if result["ok"] != true || result["job_id"] != job_id {
        return Err(invalid());
    }
    Ok(())
}
