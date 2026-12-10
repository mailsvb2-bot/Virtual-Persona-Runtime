//! Read final reconciled billing evidence from a trusted operator-only inbox.
//! No balances are stored here; settlement remains in the canonical ledger.
//! The operator must independently verify provider billing and correlation.
use super::{ProviderDescriptor, RuntimeDenyReason, ServerPricing, UsageEvidence};
use serde::Deserialize;

#[path = "http_rt1_deepgram_billing.rs"]
mod deepgram_billing;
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

pub(super) fn charge_or_pending(
    pricing: &ServerPricing,
    operation_id: &str,
    operation: &str,
    provider: &ProviderDescriptor,
    currency: Currency,
    evidence: &UsageEvidence,
) -> Result<Option<(u64, String)>, RuntimeDenyReason> {
    let deny = RuntimeDenyReason::EgressDenied;
    let mut matching = pricing.contracts.iter().filter(|contract| {
        contract.operation == operation
            && contract.provider == provider.provider
            && contract.model == provider.model
            && contract.representation == provider.representation
            && contract.currency == currency
    });
    let contract = matching.next().ok_or(deny)?;
    if matching.next().is_some() {
        return Err(deny);
    }
    let context = vpr_policy::session_budget::ReservationContext {
        operation_kind: operation.to_owned(),
        provider: provider.provider.clone(),
        model: provider.model.clone(),
        representation: provider.representation.clone(),
        persona_id: pricing.persona_id.clone(),
        persona_version: pricing.persona_version,
        currency,
        contract_evidence_ref: contract.evidence_ref.clone(),
    };
    let Some((amount, reference)) = inbox_charge(
        &pricing.owner_id,
        operation_id,
        contract.maximum_charge,
        &context,
    ) else {
        if evidence.provider_charge_microunits.is_none()
            && (operation == "avatar"
                || (operation == "stt"
                    && provider.provider == "deepgram"
                    && deepgram_billing::has_binding(&pricing.owner_id, &context)))
            && receipt_absent(operation_id)
        {
            return Ok(None);
        }
        return Err(deny);
    };
    if evidence
        .provider_charge_microunits
        .is_some_and(|charge| charge != amount)
    {
        return Err(deny);
    }
    Ok(Some((amount, reference)))
}

// An existing malformed, inaccessible or conflicting receipt is not pending.
#[cfg(not(windows))]
fn receipt_absent(operation: &str) -> bool {
    if operation.len() != 32 || !operation.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Some(dir) = std::env::var_os("VPR_RT1_RECONCILED_RECEIPT_DIR") else {
        return true;
    };
    matches!(
        std::fs::symlink_metadata(std::path::Path::new(&dir).join(format!("{operation}.json"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Validate a final receipt against the original durable tariff, not today's quote.
pub(crate) fn recover_charge(
    owner: &str,
    operation: &str,
    maximum: u64,
    context: &vpr_policy::session_budget::ReservationContext,
) -> Option<(u64, String)> {
    if let Some(amount) = inbox_charge(owner, operation, maximum, context) {
        return Some(amount);
    }
    // A conflicting operator receipt must remain quarantined, not be
    // silently replaced by a different billing source during recovery.
    if !receipt_absent(operation) {
        return None;
    }
    deepgram_billing::confirmed_charge(owner, operation, maximum, context)
}

// Synchronous generation must never wait for the Management API.
fn inbox_charge(
    owner: &str,
    operation: &str,
    maximum: u64,
    context: &vpr_policy::session_budget::ReservationContext,
) -> Option<(u64, String)> {
    if operation.len() != 32 || !operation.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let raw = read_receipt(operation).ok()?;
    validate_receipt(&raw, owner, operation, maximum, context)
}

// The same verifier serves live settlement and restart recovery. Keep
// parsing separate from filesystem access for deterministic acceptance.
fn validate_receipt(
    raw: &[u8],
    owner: &str,
    operation: &str,
    maximum: u64,
    context: &vpr_policy::session_budget::ReservationContext,
) -> Option<(u64, String)> {
    let receipt: Receipt = serde_json::from_slice(raw).ok()?;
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
    Some((receipt.charge_microunits, receipt.provider_receipt_ref))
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

#[cfg(windows)]
fn receipt_absent(operation: &str) -> bool {
    // Do not silently ignore a configured legacy file inbox.
    if std::env::var_os("VPR_RT1_RECONCILED_RECEIPT_DIR").is_some() {
        return false;
    }
    matches!(vpr_owner_lab::load_rt1_receipt(operation), Ok(None))
}

#[cfg(windows)]
fn read_receipt(operation_id: &str) -> Result<Vec<u8>, RuntimeDenyReason> {
    let deny = RuntimeDenyReason::EgressDenied;
    if std::env::var_os("VPR_RT1_RECONCILED_RECEIPT_DIR").is_some() {
        return Err(deny);
    }
    vpr_owner_lab::load_rt1_receipt(operation_id)
        .map_err(|_| deny)?
        .map(String::into_bytes)
        .ok_or(deny)
}

#[cfg(not(any(unix, windows)))]
fn read_receipt(_operation_id: &str) -> Result<Vec<u8>, RuntimeDenyReason> {
    // No insecure filesystem fallback on platforms without private-mode checks.
    Err(RuntimeDenyReason::EgressDenied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vpr_policy::session_budget::{ReservationContext, SessionBudget};

    #[test]
    fn final_receipt_and_stop_are_independently_required_after_restart() {
        let owner = "owner-a";
        let operation = "0123456789abcdef0123456789abcdef";
        let context = ReservationContext {
            operation_kind: "avatar".into(),
            provider: "rt1-operation-worker".into(),
            model: "durable-aiortc-pcm".into(),
            representation: None,
            persona_id: "persona-a".into(),
            persona_version: 1,
            currency: Currency::USD,
            contract_evidence_ref: "test-contract".into(),
        };
        let receipt = json!({
            "operation_id": operation,
            "owner_id": owner,
            "persona_id": "persona-a",
            "persona_version": 1,
            "operation": "avatar",
            "provider": "rt1-operation-worker",
            "model": "durable-aiortc-pcm",
            "representation": null,
            "currency": "USD",
            "charge_microunits": 20,
            "contract_evidence_ref": "test-contract",
            "provider_receipt_ref": "fixture-only",
            "final_charge": true
        });
        let verify = |value: &serde_json::Value| {
            validate_receipt(
                &serde_json::to_vec(value).unwrap(),
                owner,
                operation,
                80,
                &context,
            )
        };
        let mut budget = SessionBudget::new_denominated(100, Currency::USD);
        budget.reserve(operation, 80).unwrap();
        budget.bind_context(operation, context.clone()).unwrap();
        let mut restored: SessionBudget =
            serde_json::from_slice(&serde_json::to_vec(&budget).unwrap()).unwrap();
        assert_eq!(verify(&receipt), Some((20, "fixture-only".into())));
        assert!(restored.settle(operation, 20).is_err());
        assert_eq!(restored.usage(), Ok((0, 80)));
        restored.confirm_avatar_stop(operation).unwrap();
        for (field, invalid) in [
            ("owner_id", json!("owner-b")),
            ("operation_id", json!("other-operation")),
            ("persona_version", json!(2)),
            ("currency", json!("EUR")),
            ("contract_evidence_ref", json!("other-contract")),
            ("provider_receipt_ref", json!("")),
            ("final_charge", json!(false)),
            ("charge_microunits", json!(81)),
        ] {
            let mut conflicting = receipt.clone();
            conflicting[field] = invalid;
            assert_eq!(verify(&conflicting), None, "{field}");
            assert_eq!(restored.usage(), Ok((0, 80)));
        }
        restored
            .settle_with_receipt(operation, verify(&receipt).unwrap().0, Some("fixture-only"))
            .unwrap();
        restored
            .settle_with_receipt(operation, verify(&receipt).unwrap().0, Some("fixture-only"))
            .unwrap();
        assert!(restored.settle(operation, 21).is_err());
        assert_eq!(restored.usage(), Ok((20, 0)));
        assert_eq!(restored.remaining(), Ok(80));
    }
}
