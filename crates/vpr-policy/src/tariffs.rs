//! Versioned reference tariffs. Estimates are never provider receipts or visitor prices.
//! No balances or provider dispatch are owned here.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillingUnit {
    InputToken,
    CachedInputToken,
    OutputToken,
    Character,
    AudioMillisecond,
    VideoMillisecond,
    Request,
    Credit,
    ComputeMillisecond,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Currency {
    USD,
    RUB,
    EUR,
    CNY,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceTariff {
    pub provider: String,
    pub model: String,
    pub variant: String,
    pub revision: String,
    pub source: String,
    pub currency: Currency,
    pub unit: BillingUnit,
    pub price_microunits: u64,
    pub units_per_price: u64,
    pub verified_at_millis: u64,
    pub expires_at_millis: u64,
    pub round_up_blocks: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstimatedCost {
    pub currency: Currency,
    pub microunits: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TariffError {
    Invalid,
    Stale,
    Overflow,
}

impl ReferenceTariff {
    /// Calculate a reference estimate only, rounding upward to a currency microunit.
    /// # Errors
    /// Rejects invalid, expired or overflowing tariffs.
    pub fn estimate(&self, units: u64, now_millis: u64) -> Result<EstimatedCost, TariffError> {
        if self.provider.trim().is_empty()
            || self.model.trim().is_empty()
            || self.variant.trim().is_empty()
            || self.revision.trim().is_empty()
            || !self.source.starts_with("https://")
            || self.units_per_price == 0
            || self.expires_at_millis <= self.verified_at_millis
        {
            return Err(TariffError::Invalid);
        }
        if now_millis < self.verified_at_millis || now_millis >= self.expires_at_millis {
            return Err(TariffError::Stale);
        }
        let denominator = u128::from(self.units_per_price);
        let price = u128::from(self.price_microunits);
        let units = u128::from(units);
        let amount = if self.round_up_blocks {
            units.div_ceil(denominator).checked_mul(price)
        } else {
            units
                .checked_mul(price)
                .map(|value| value.div_ceil(denominator))
        }
        .and_then(|value| u64::try_from(value).ok())
        .ok_or(TariffError::Overflow)?;
        Ok(EstimatedCost {
            currency: self.currency,
            microunits: amount,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_is_currency_typed_and_expires() {
        let tariff = ReferenceTariff {
            provider: "example".into(),
            model: "model".into(),
            variant: "standard".into(),
            revision: "v1".into(),
            source: "https://example.com/pricing".into(),
            currency: Currency::RUB,
            unit: BillingUnit::AudioMillisecond,
            price_microunits: 162_600,
            units_per_price: 15_000,
            verified_at_millis: 10,
            expires_at_millis: 20,
            round_up_blocks: true,
        };
        assert_eq!(
            tariff.estimate(15_001, 10),
            Ok(EstimatedCost {
                currency: Currency::RUB,
                microunits: 325_200,
            })
        );
        assert_eq!(tariff.estimate(1, 20), Err(TariffError::Stale));
        assert_eq!(tariff.estimate(1, 9), Err(TariffError::Stale));
    }
}
