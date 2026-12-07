//! Explicitly attested all-inclusive token settlement contracts.
//! No public list prices, floating point, or inferred token counts.
use serde::Deserialize;
use vpr_integration::{ProviderDescriptor, UsageEvidence, UsageUnit};
use vpr_policy::tariffs::Currency;
use vpr_runtime::RuntimeDenyReason;

use super::{Contract, ServerPricing};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TokenTariff {
    input_microunits_per_million: u64,
    output_microunits_per_million: u64,
    // Operator attests that these rates cover every billable token category,
    // that the selected adapter supplies final totals, and that no other
    // fee, tax, cache discount or hidden reasoning adjustment applies.
    final_usage_is_complete: bool,
    maximum_input_tokens: u64,
    maximum_output_tokens: u64,
    // Independently verified upper bounds for the exact model and wire framing.
    tokens_per_input_byte_upper_bound: u32,
    framing_tokens_upper_bound: u64,
}

pub(super) fn validate_quote(contract: &Contract) -> Result<(), RuntimeDenyReason> {
    let Some(tariff) = &contract.final_token_tariff else {
        return Ok(());
    };
    if contract.operation != "llm"
        || !tariff.final_usage_is_complete
        || !matches!(
            contract.provider.as_str(),
            "anthropic" | "openai-compatible"
        )
        || tariff.tokens_per_input_byte_upper_bound == 0
        || tariff.framing_tokens_upper_bound == 0
        || tariff.framing_tokens_upper_bound > tariff.maximum_input_tokens
        || tariff.maximum_input_tokens == 0
        || tariff.maximum_output_tokens == 0
        || u32::try_from(tariff.maximum_output_tokens).is_err()
        || tariff.input_microunits_per_million == 0
        || tariff.output_microunits_per_million == 0
        || charge(
            tariff,
            tariff.maximum_input_tokens,
            tariff.maximum_output_tokens,
        )
        .is_none_or(|amount| amount > contract.maximum_charge)
    {
        return Err(RuntimeDenyReason::EgressDenied);
    }
    Ok(())
}

pub(super) fn dispatch_limit(tariff: &TokenTariff) -> vpr_integration::FinancialDispatchLimit {
    vpr_integration::FinancialDispatchLimit::LlmTokens {
        maximum_input_tokens: tariff.maximum_input_tokens,
        maximum_output_tokens: u32::try_from(tariff.maximum_output_tokens).unwrap_or(0),
        tokens_per_input_byte_upper_bound: tariff.tokens_per_input_byte_upper_bound,
        framing_tokens_upper_bound: tariff.framing_tokens_upper_bound,
    }
}

pub(super) fn confirmed_charge(
    pricing: &ServerPricing,
    provider: &ProviderDescriptor,
    currency: Currency,
    usage: &UsageEvidence,
) -> Result<Option<u64>, RuntimeDenyReason> {
    let deny = RuntimeDenyReason::EgressDenied;
    let mut matching = pricing.contracts.iter().filter(|contract| {
        contract.operation == "llm"
            && contract.provider == provider.provider
            && contract.model == provider.model
            && contract.representation == provider.representation
            && contract.currency == currency
    });
    let contract = matching.next().ok_or(deny)?;
    if matching.next().is_some() {
        return Err(deny);
    }
    let Some(tariff) = &contract.final_token_tariff else {
        return Ok(None);
    };
    validate_quote(contract)?;
    if !tariff.final_usage_is_complete
        || tariff.maximum_input_tokens == 0
        || tariff.maximum_output_tokens == 0
        || tariff.input_microunits_per_million == 0
        || tariff.output_microunits_per_million == 0
        || !matches!(
            provider.provider.as_str(),
            "anthropic" | "openai-compatible"
        )
        || usage.input_unit != Some(UsageUnit::Token)
        || usage.output_unit != Some(UsageUnit::Token)
    {
        return Err(deny);
    }
    let input = usage.input_units.ok_or(deny)?;
    let output = usage.output_units.ok_or(deny)?;
    if input > tariff.maximum_input_tokens || output > tariff.maximum_output_tokens {
        return Err(deny);
    }
    let amount = charge(tariff, input, output).ok_or(deny)?;
    if amount > contract.maximum_charge
        || usage
            .provider_charge_microunits
            .is_some_and(|reported| reported != amount)
    {
        return Err(deny);
    }
    Ok(Some(amount))
}

fn charge(tariff: &TokenTariff, input: u64, output: u64) -> Option<u64> {
    let input = u128::from(input).checked_mul(u128::from(tariff.input_microunits_per_million))?;
    let output =
        u128::from(output).checked_mul(u128::from(tariff.output_microunits_per_million))?;
    let numerator = input.checked_add(output)?;
    // Contract specifies rounding once, upward to the ledger's smallest unit.
    u64::try_from(numerator.div_ceil(1_000_000)).ok()
}
