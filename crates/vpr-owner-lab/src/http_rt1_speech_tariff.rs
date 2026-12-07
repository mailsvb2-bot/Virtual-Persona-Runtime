//! Contract-scoped speech billing based on completed synthesis evidence.
use serde::Deserialize;
use vpr_integration::{ProviderDescriptor, UsageEvidence, UsageUnit};
use vpr_policy::tariffs::Currency;
use vpr_runtime::RuntimeDenyReason;

use super::{Contract, ServerPricing};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpeechTariff {
    microunits_per_million_characters: u64,
    maximum_characters: u64,
    // Requires an operator-verified contract that bills exactly the submitted
    // Unicode scalar count, including whitespace, with no additional charges.
    submitted_scalar_count_is_final: bool,
}

impl SpeechTariff {
    pub(super) fn dispatch_limit(&self) -> vpr_integration::FinancialDispatchLimit {
        vpr_integration::FinancialDispatchLimit::TextCharacters(self.maximum_characters)
    }

    fn charge(&self, characters: u64) -> Option<u64> {
        let numerator = u128::from(characters)
            .checked_mul(u128::from(self.microunits_per_million_characters))?;
        u64::try_from(numerator.div_ceil(1_000_000)).ok()
    }
}

pub(super) fn validate_quote(contract: &Contract) -> Result<(), RuntimeDenyReason> {
    let Some(tariff) = &contract.final_speech_tariff else {
        return Ok(());
    };
    if contract.operation != "tts"
        || !matches!(contract.provider.as_str(), "elevenlabs" | "openai-speech")
        || contract.local_no_provider_fee
        || !tariff.submitted_scalar_count_is_final
        || tariff.microunits_per_million_characters == 0
        || tariff.maximum_characters == 0
        || tariff
            .charge(tariff.maximum_characters)
            .is_none_or(|amount| amount > contract.maximum_charge)
    {
        return Err(RuntimeDenyReason::EgressDenied);
    }
    Ok(())
}

pub(super) fn confirmed_charge(
    pricing: &ServerPricing,
    provider: &ProviderDescriptor,
    currency: Currency,
    usage: &UsageEvidence,
) -> Result<Option<u64>, RuntimeDenyReason> {
    let deny = RuntimeDenyReason::EgressDenied;
    let mut matching = pricing.contracts.iter().filter(|contract| {
        contract.operation == "tts"
            && contract.provider == provider.provider
            && contract.model == provider.model
            && contract.representation == provider.representation
            && contract.currency == currency
    });
    let contract = matching.next().ok_or(deny)?;
    if matching.next().is_some() {
        return Err(deny);
    }
    let Some(tariff) = &contract.final_speech_tariff else {
        return Ok(None);
    };
    validate_quote(contract)?;
    if usage.input_unit != Some(UsageUnit::TextCharacter)
        || usage.output_unit != Some(UsageUnit::AudioMillisecond)
        || usage.output_units.is_none_or(|duration| duration == 0)
    {
        return Err(deny);
    }
    let characters = usage.input_units.ok_or(deny)?;
    if characters == 0 || characters > tariff.maximum_characters {
        return Err(deny);
    }
    let amount = tariff.charge(characters).ok_or(deny)?;
    if amount > contract.maximum_charge
        || usage
            .provider_charge_microunits
            .is_some_and(|reported| reported != amount)
    {
        return Err(deny);
    }
    Ok(Some(amount))
}
