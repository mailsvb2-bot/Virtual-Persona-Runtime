//! Read final reconciled billing evidence from a trusted operator-only inbox.
//! No balances are stored here; settlement remains in the canonical ledger.
//! The operator must independently verify provider billing and correlation.
use super::{ProviderDescriptor, RuntimeDenyReason, ServerPricing, UsageEvidence};
use serde::Deserialize;
use vpr_policy::tariffs::Currency;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    operation_id: String,
    owner_id: String,
    persona_id: String,
    persona_version: u64,
    operation: String,
    provider: String,
    model: String,
    representation: Option<String>,
    currency: Currency,
    charge_microunits: u64,
    contract_evidence_ref: String,
    provider_receipt_ref: String,
    final_charge: bool,
}

pub(super) fn confirmed_charge(
    pricing: &ServerPricing,
    operation_id: &str,
    operation: &str,
    provider: &ProviderDescriptor,
    currency: Currency,
    evidence: &UsageEvidence,
) -> Result<u64, RuntimeDenyReason> {
    let deny = RuntimeDenyReason::EgressDenied;
    if operation_id.len() != 32 || !operation_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(deny);
    }
    let raw = read_receipt(operation_id)?;
    let receipt: Receipt = serde_json::from_slice(&raw).map_err(|_| deny)?;
    if receipt.operation_id != operation_id
        || receipt.operation != operation
        || receipt.currency != currency
        || receipt.owner_id != pricing.owner_id
        || receipt.persona_id != pricing.persona_id
        || receipt.persona_version != pricing.persona_version
        || receipt.provider != provider.provider
        || receipt.model != provider.model
        || receipt.representation != provider.representation
        || receipt.provider_receipt_ref.trim().is_empty()
        || !receipt.final_charge
        || evidence
            .provider_charge_microunits
            .is_some_and(|charge| charge != receipt.charge_microunits)
    {
        return Err(deny);
    }
    let mut matching = pricing.contracts.iter().filter(|contract| {
        contract.operation == receipt.operation
            && contract.provider == receipt.provider
            && contract.model == receipt.model
            && contract.representation == receipt.representation
            && contract.currency == receipt.currency
            && contract.evidence_ref == receipt.contract_evidence_ref
    });
    let contract = matching.next().ok_or(deny)?;
    if matching.next().is_some() || receipt.charge_microunits > contract.maximum_charge {
        return Err(deny);
    }
    Ok(receipt.charge_microunits)
}

/// Validate a final receipt against the original durable tariff, not today's quote.
pub(crate) fn recover_charge(
    owner: &str,
    operation: &str,
    maximum: u64,
    context: &vpr_policy::session_budget::ReservationContext,
) -> Option<u64> {
    if operation.len() != 32 || !operation.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let receipt: Receipt = serde_json::from_slice(&read_receipt(operation).ok()?).ok()?;
    if receipt.operation_id != operation
        || receipt.owner_id != owner
        || receipt.persona_id != context.persona_id
        || receipt.persona_version != context.persona_version
        || receipt.operation != context.operation_kind
        || receipt.provider != context.provider
        || receipt.model != context.model
        || receipt.representation != context.representation
        || receipt.currency != context.currency
        || receipt.contract_evidence_ref != context.contract_evidence_ref
        || receipt.provider_receipt_ref.trim().is_empty()
        || !receipt.final_charge
        || receipt.charge_microunits > maximum
    {
        return None;
    }
    Some(receipt.charge_microunits)
}

#[cfg(unix)]
fn read_receipt(operation_id: &str) -> Result<Vec<u8>, RuntimeDenyReason> {
    use std::fs::{File, symlink_metadata};
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let deny = RuntimeDenyReason::EgressDenied;
    let dir = std::env::var_os("VPR_RT1_RECONCILED_RECEIPT_DIR").ok_or(deny)?;
    let dir = std::path::Path::new(&dir);
    let meta = symlink_metadata(dir).map_err(|_| deny)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(deny);
    }
    let path = dir.join(format!("{operation_id}.json"));
    let initial = symlink_metadata(&path).map_err(|_| deny)?;
    if !initial.is_file()
        || initial.permissions().mode() & 0o077 != 0
        || initial.uid() != meta.uid()
        || initial.nlink() != 1
        || initial.len() > 65_536
    {
        return Err(deny);
    }
    let file = File::open(path).map_err(|_| deny)?;
    let opened = file.metadata().map_err(|_| deny)?;
    if initial.dev() != opened.dev()
        || initial.ino() != opened.ino()
        || opened.permissions().mode() & 0o077 != 0
        || opened.uid() != meta.uid()
        || opened.nlink() != 1
    {
        return Err(deny);
    }
    let mut raw = Vec::new();
    file.take(65_537).read_to_end(&mut raw).map_err(|_| deny)?;
    if raw.len() > 65_536 {
        return Err(deny);
    }
    Ok(raw)
}

#[cfg(not(unix))]
fn read_receipt(_operation_id: &str) -> Result<Vec<u8>, RuntimeDenyReason> {
    // No insecure filesystem fallback on platforms without private-mode checks.
    Err(RuntimeDenyReason::EgressDenied)
}
