//! Pre-dispatch audio bound; actual charges still require reconciled receipts.
use serde::Deserialize;
use vpr_integration::FinancialDispatchLimit;
use vpr_runtime::RuntimeDenyReason;

use super::Contract;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SttTariff {
    maximum_audio_millis: u64,
    // Operator-verified all-inclusive ceiling, including minimum fees,
    // rounding and any provider-specific billing increments.
    maximum_charge_for_audio_millis: u64,
    audio_duration_bounds_all_charges: bool,
}

impl SttTariff {
    pub(super) fn dispatch_limit(&self) -> FinancialDispatchLimit {
        FinancialDispatchLimit::SttAudioMillis(self.maximum_audio_millis)
    }
}

pub(super) fn validate_quote(contract: &Contract) -> Result<(), RuntimeDenyReason> {
    let Some(tariff) = &contract.stt_tariff else {
        return Ok(());
    };
    if contract.operation != "stt"
        || contract.provider != "deepgram"
        || !tariff.audio_duration_bounds_all_charges
        || tariff.maximum_audio_millis == 0
        || tariff.maximum_charge_for_audio_millis == 0
        || tariff.maximum_charge_for_audio_millis > contract.maximum_charge
    {
        return Err(RuntimeDenyReason::EgressDenied);
    }
    Ok(())
}
