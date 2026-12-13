//! Operator-attested bounded quotes, never public reference prices.
//! Final charges require an operator-reconciled, exact-operation receipt.
use serde::Deserialize;

#[path = "http_rt1_pricing_receipts.rs"]
mod receipts;
#[path = "http_rt1_speech_tariff.rs"]
mod speech_tariff;
#[path = "http_rt1_stt_tariff.rs"]
mod stt_tariff;
#[path = "http_rt1_token_tariff.rs"]
mod token_tariff;
pub(crate) use receipts::recover_charge;
use vpr_integration::{ProviderDescriptor, UsageEvidence};
use vpr_owner_lab::{VerifiedProviderPricing, VerifiedProviderQuote, VisitorOwnerBinding};
use vpr_policy::{representation_rights::RepresentationKind, tariffs::Currency};
use vpr_runtime::{ProviderOperation, RuntimeDenyReason};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    owner_id: String,
    persona_id: String,
    persona_version: u64,
    operation: String,
    provider: String,
    model: String,
    representation: Option<String>,
    maximum_charge: u64,
    currency: Currency,
    representations: Vec<(String, RepresentationKind)>,
    commercial: bool,
    territory: Option<String>,
    evidence_ref: String,
    expires_at_millis: u64,
    // Explicit contract term, not inferred from a public tariff.
    #[serde(default)]
    local_no_provider_fee: bool,
    #[serde(default)]
    biometric_preparation_egress: bool,
    #[serde(default)]
    final_token_tariff: Option<token_tariff::TokenTariff>,
    #[serde(default)]
    final_speech_tariff: Option<speech_tariff::SpeechTariff>,
    #[serde(default)]
    stt_tariff: Option<stt_tariff::SttTariff>,
    #[serde(default)]
    avatar_tariff: Option<AvatarTariff>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AvatarTariff {
    maximum_session_millis: u64,
    maximum_total_charge: u64,
    stop_tail_millis: u64,
    includes_create_stop_and_billing_tail: bool,
}

#[derive(Debug)]
pub(crate) struct ServerPricing {
    contracts: Vec<Contract>,
    owner_id: String,
    persona_id: String,
    persona_version: u64,
    worker_operation_id: String,
}

fn now() -> Result<u64, RuntimeDenyReason> {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| RuntimeDenyReason::InternalError)?;
    u64::try_from(elapsed.as_millis()).map_err(|_| RuntimeDenyReason::InternalError)
}

impl ServerPricing {
    pub(crate) fn preparation_quote(
        &self,
        provider: &ProviderDescriptor,
        voice: bool,
    ) -> Result<(VerifiedProviderQuote, String), RuntimeDenyReason> {
        let deny = RuntimeDenyReason::EgressDenied;
        let digest = provider.representation.as_deref().ok_or(deny)?;
        let (operation, kind) = if voice {
            ("voice_preparation", RepresentationKind::Voice)
        } else {
            ("appearance_preparation", RepresentationKind::Face)
        };
        let mut matching = self.contracts.iter().filter(|contract| {
            contract.operation == operation
                && contract.provider == provider.provider
                && contract.model == provider.model
                && contract.representation == provider.representation
        });
        let contract = matching.next().ok_or(deny)?;
        if matching.next().is_some()
            || !contract.biometric_preparation_egress
            || contract.maximum_charge == 0
            || contract.evidence_ref.trim().is_empty()
            || contract.expires_at_millis <= now()?
            || contract.commercial
            || contract.territory.is_some()
            || contract.local_no_provider_fee
            || contract.final_token_tariff.is_some()
            || contract.final_speech_tariff.is_some()
            || contract.stt_tariff.is_some()
            || contract.avatar_tariff.is_some()
            || contract.representations != [(digest.to_owned(), kind)]
        {
            return Err(deny);
        }
        Ok((
            VerifiedProviderQuote {
                maximum_charge: contract.maximum_charge,
                currency: contract.currency,
                representations: contract.representations.clone(),
                commercial: false,
                territory: None,
            },
            contract.evidence_ref.clone(),
        ))
    }

    pub(crate) fn load(
        owner: &VisitorOwnerBinding,
        worker_operation_id: &str,
    ) -> Result<Self, RuntimeDenyReason> {
        if worker_operation_id.len() != 32
            || !worker_operation_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        let raw = std::env::var("VPR_RT1_VERIFIED_PROVIDER_CONTRACTS")
            .map_err(|_| RuntimeDenyReason::EgressDenied)?;
        let contracts: Vec<Contract> =
            serde_json::from_str(&raw).map_err(|_| RuntimeDenyReason::EgressDenied)?;
        let contracts: Vec<_> = contracts
            .into_iter()
            .filter(|contract| {
                contract.owner_id == owner.owner_id
                    && contract.persona_id == owner.persona_id
                    && contract.persona_version == owner.persona_version
            })
            .collect();
        if contracts.is_empty() {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        Ok(Self {
            contracts,
            owner_id: owner.owner_id.clone(),
            persona_id: owner.persona_id.clone(),
            persona_version: owner.persona_version,
            worker_operation_id: worker_operation_id.to_owned(),
        })
    }
}

fn operation_name(operation: ProviderOperation) -> &'static str {
    match operation {
        ProviderOperation::Llm => "llm",
        ProviderOperation::Stt => "stt",
        ProviderOperation::Tts => "tts",
        ProviderOperation::Avatar => "avatar",
    }
}

impl VerifiedProviderPricing for ServerPricing {
    fn avatar_operation_id(&self) -> Option<&str> {
        Some(&self.worker_operation_id)
    }

    fn dispatch_limit(
        &self,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
    ) -> Option<vpr_integration::FinancialDispatchLimit> {
        let contract = self.contracts.iter().find(|contract| {
            contract.operation == operation_name(operation)
                && contract.provider == provider.provider
                && contract.model == provider.model
                && contract.representation == provider.representation
        })?;
        if operation == ProviderOperation::Avatar {
            let tariff = contract.avatar_tariff.as_ref()?;
            return tariff
                .maximum_session_millis
                .checked_sub(tariff.stop_tail_millis)
                .filter(|duration| *duration > 0)
                .map(vpr_integration::FinancialDispatchLimit::AvatarSessionMillis);
        }
        if let Some(tariff) = &contract.stt_tariff {
            return Some(tariff.dispatch_limit());
        }
        if let Some(tariff) = &contract.final_token_tariff {
            return Some(token_tariff::dispatch_limit(tariff));
        }
        if let Some(tariff) = &contract.final_speech_tariff {
            return Some(tariff.dispatch_limit());
        }
        None
    }

    fn contract_evidence_ref(
        &self,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
    ) -> Option<&str> {
        let kind = operation_name(operation);
        let mut matching = self.contracts.iter().filter(|contract| {
            contract.operation == kind
                && contract.provider == provider.provider
                && contract.model == provider.model
                && contract.representation == provider.representation
        });
        let contract = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Some(&contract.evidence_ref)
    }

    fn allows_tariff_settlement(
        &self,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
    ) -> bool {
        let mut matching = self.contracts.iter().filter(|contract| {
            contract.operation == operation_name(operation)
                && contract.provider == provider.provider
                && contract.model == provider.model
                && contract.representation == provider.representation
        });
        let Some(contract) = matching.next() else {
            return false;
        };
        if matching.next().is_some() {
            return false;
        }
        match operation {
            ProviderOperation::Llm => {
                contract.final_token_tariff.is_some()
                    && token_tariff::validate_quote(contract).is_ok()
            }
            ProviderOperation::Tts => {
                (contract.final_speech_tariff.is_some()
                    && speech_tariff::validate_quote(contract).is_ok())
                    || (contract.local_no_provider_fee
                        && matches!(provider.provider.as_str(), "piper" | "windows-sapi"))
            }
            _ => false,
        }
    }

    fn quote(
        &self,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
    ) -> Result<VerifiedProviderQuote, RuntimeDenyReason> {
        let operation = operation_name(operation);
        let mut matches = self.contracts.iter().filter(|contract| {
            contract.operation == operation
                && contract.provider == provider.provider
                && contract.model == provider.model
                && contract.representation == provider.representation
        });
        let contract = matches.next().ok_or(RuntimeDenyReason::EgressDenied)?;
        if matches.next().is_some()
            || contract.evidence_ref.trim().is_empty()
            || contract.expires_at_millis <= now()?
            || contract.representations.is_empty()
            || contract.maximum_charge == 0
        {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        if operation == "avatar" {
            let tariff = contract
                .avatar_tariff
                .as_ref()
                .ok_or(RuntimeDenyReason::EgressDenied)?;
            if !(1..=86_400_000).contains(&tariff.maximum_session_millis)
                || tariff.stop_tail_millis < 5_000
                || tariff.stop_tail_millis >= tariff.maximum_session_millis
                || tariff.maximum_total_charge == 0
                || tariff.maximum_total_charge > contract.maximum_charge
                || !tariff.includes_create_stop_and_billing_tail
            {
                return Err(RuntimeDenyReason::EgressDenied);
            }
        } else if contract.avatar_tariff.is_some() {
            return Err(RuntimeDenyReason::EgressDenied);
        }
        speech_tariff::validate_quote(contract)?;
        token_tariff::validate_quote(contract)?;
        stt_tariff::validate_quote(contract)?;
        Ok(VerifiedProviderQuote {
            maximum_charge: contract.maximum_charge,
            currency: contract.currency,
            representations: contract.representations.clone(),
            commercial: contract.commercial,
            territory: contract.territory.clone(),
        })
    }

    fn confirmed_charge(
        &self,
        operation_id: &str,
        provider: &ProviderDescriptor,
        evidence: &UsageEvidence,
    ) -> Result<u64, RuntimeDenyReason> {
        // The unscoped API cannot prove the original reservation currency/type.
        let _ = (operation_id, provider, evidence);
        Err(RuntimeDenyReason::EgressDenied)
    }

    fn final_receipt_or_pending(
        &self,
        operation_id: &str,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
        currency: Currency,
        evidence: &UsageEvidence,
    ) -> Result<Option<(u64, Option<String>)>, RuntimeDenyReason> {
        if operation == ProviderOperation::Llm
            && let Some(amount) =
                token_tariff::confirmed_charge(self, provider, currency, evidence)?
        {
            return Ok(Some((amount, None)));
        }
        if operation == ProviderOperation::Tts {
            if let Some(amount) =
                speech_tariff::confirmed_charge(self, provider, currency, evidence)?
            {
                return Ok(Some((amount, None)));
            }
            let mut matching = self.contracts.iter().filter(|contract| {
                contract.operation == "tts"
                    && contract.provider == provider.provider
                    && contract.model == provider.model
                    && contract.representation == provider.representation
                    && contract.currency == currency
            });
            if let Some(contract) = matching.next()
                && matching.next().is_none()
                && contract.local_no_provider_fee
                && matches!(provider.provider.as_str(), "piper" | "windows-sapi")
                && evidence.provider_charge_microunits == Some(0)
            {
                return Ok(Some((0, None)));
            }
        }
        receipts::charge_or_pending(
            self,
            operation_id,
            operation_name(operation),
            provider,
            currency,
            evidence,
        )
        .map(|charge| charge.map(|(amount, reference)| (amount, Some(reference))))
    }

    fn confirmed_reserved_charge(
        &self,
        operation_id: &str,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
        currency: Currency,
        evidence: &UsageEvidence,
    ) -> Result<u64, RuntimeDenyReason> {
        self.final_receipt_or_pending(operation_id, operation, provider, currency, evidence)?
            .map(|(amount, _)| amount)
            .ok_or(RuntimeDenyReason::EgressDenied)
    }

    fn final_charge_or_pending(
        &self,
        operation_id: &str,
        operation: ProviderOperation,
        provider: &ProviderDescriptor,
        currency: Currency,
        evidence: &UsageEvidence,
    ) -> Result<Option<u64>, RuntimeDenyReason> {
        self.final_receipt_or_pending(operation_id, operation, provider, currency, evidence)
            .map(|charge| charge.map(|(amount, _)| amount))
    }
}
