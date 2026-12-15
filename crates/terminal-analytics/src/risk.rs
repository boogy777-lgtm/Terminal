//! Deterministic local single-instrument scenario assessment.
//!
//! Prices are minor currency units per underlying unit; multiplier is underlying
//! units per contract. Gross is `abs(contracts) * price * multiplier`, and
//! equity basis points are `ceil(gross * 10_000 / equity)`. A failed input or
//! calculation is unknown, never a favorable assessment.

use serde::{Deserialize, Serialize};

/// Version of the formulas and validation rules, independent of policy revision.
pub const ALGORITHM_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    LocalEntry,
    LocalImport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observed<T> {
    pub value: T,
    pub origin: Origin,
    /// Timestamp in seconds on the same timeline as `now`.
    pub as_of: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Money {
    pub minor: i64,
    /// Uppercase ASCII ISO-style currency code; membership is not verified.
    pub currency: [u8; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Portfolio {
    pub instrument: String,
    pub contracts: Option<Observed<i64>>,
    pub price: Option<Observed<Money>>,
    pub multiplier: Option<Observed<i64>>,
    pub equity: Option<Observed<Money>>,
    pub available_margin: Option<Observed<Money>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskPolicy {
    /// Zero is not a valid activated policy revision.
    pub revision: u64,
    pub max_age_seconds: u64,
    pub max_gross: Money,
    pub max_equity_bps: u32,
    pub min_available_margin: Option<Money>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exposure {
    pub signed_contracts: i64,
    pub gross: Money,
    pub equity_bps: u64,
    pub exceeds_limit: bool,
}

/// The input or policy field to which a reason applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Field {
    Instrument,
    Contracts,
    Price,
    Multiplier,
    Equity,
    AvailableMargin,
    PolicyRevision,
    MaxGross,
    MinAvailableMargin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    Missing(Field),
    Stale(Field),
    Future(Field),
    Invalid(Field),
    Overflow,
    MixedUnits(Field),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Assessment {
    Unknown(Reason),
    Evaluated(Exposure),
}

fn currency_valid(currency: [u8; 3]) -> bool {
    currency.iter().all(u8::is_ascii_uppercase)
}

fn observation<T: Copy>(
    value: Option<Observed<T>>,
    field: Field,
    now: i64,
    max_age_seconds: u64,
) -> Result<T, Reason> {
    let value = value.ok_or(Reason::Missing(field))?;
    // Wide subtraction handles both extremes of the timestamp representation.
    let age = i128::from(now) - i128::from(value.as_of);
    if age < 0 {
        return Err(Reason::Future(field));
    }
    if age > i128::from(max_age_seconds) {
        return Err(Reason::Stale(field));
    }
    Ok(value.value)
}

fn money(value: Money, field: Field, currency: [u8; 3], positive: bool) -> Result<i64, Reason> {
    if !currency_valid(value.currency) || value.minor < 0 || (positive && value.minor == 0) {
        return Err(Reason::Invalid(field));
    }
    if value.currency != currency {
        return Err(Reason::MixedUnits(field));
    }
    Ok(value.minor)
}

impl RiskPolicy {
    /// Validate before activation, independently of any portfolio being loaded.
    pub fn validate(&self) -> Result<(), Reason> {
        if self.revision == 0 {
            return Err(Reason::Invalid(Field::PolicyRevision));
        }
        let currency = self.max_gross.currency;
        money(self.max_gross, Field::MaxGross, currency, false)?;
        if let Some(floor) = self.min_available_margin {
            money(floor, Field::MinAvailableMargin, currency, false)?;
        }
        Ok(())
    }
}

/// Evaluate a signed contract change against host-owned policy.
///
/// The age boundary is inclusive. A limit is exceeded only when gross or the
/// conservatively rounded equity basis points are greater than the limit, or
/// when the observed available margin is below its configured floor. Margin is
/// the observed account value, not a forecast of margin after the scenario.
pub fn evaluate(
    portfolio: &Portfolio,
    policy: &RiskPolicy,
    change_contracts: i64,
    now: i64,
) -> Assessment {
    fn checked(
        p: &Portfolio,
        policy: &RiskPolicy,
        change: i64,
        now: i64,
    ) -> Result<Exposure, Reason> {
        policy.validate()?;
        let currency = policy.max_gross.currency;
        let floor = policy.min_available_margin.map(|v| v.minor);
        if p.instrument.trim().is_empty() {
            return Err(Reason::Invalid(Field::Instrument));
        }
        let age = policy.max_age_seconds;
        let contracts = observation(p.contracts, Field::Contracts, now, age)?;
        let price = money(
            observation(p.price, Field::Price, now, age)?,
            Field::Price,
            currency,
            true,
        )?;
        let multiplier = observation(p.multiplier, Field::Multiplier, now, age)?;
        if multiplier <= 0 {
            return Err(Reason::Invalid(Field::Multiplier));
        }
        let equity = money(
            observation(p.equity, Field::Equity, now, age)?,
            Field::Equity,
            currency,
            true,
        )?;
        let margin = match (p.available_margin, floor) {
            (Some(value), _) => Some(money(
                observation(Some(value), Field::AvailableMargin, now, age)?,
                Field::AvailableMargin,
                currency,
                false,
            )?),
            (None, Some(_)) => return Err(Reason::Missing(Field::AvailableMargin)),
            (None, None) => None,
        };
        let signed_contracts = contracts.checked_add(change).ok_or(Reason::Overflow)?;
        let gross = i128::from(signed_contracts)
            .abs()
            .checked_mul(i128::from(price))
            .and_then(|v| v.checked_mul(i128::from(multiplier)))
            .ok_or(Reason::Overflow)?;
        let gross_minor = i64::try_from(gross).map_err(|_| Reason::Overflow)?;
        let numerator = gross.checked_mul(10_000).ok_or(Reason::Overflow)?;
        let denominator = i128::from(equity);
        // Avoid adding denominator - 1, which can overflow in general.
        let rounded = numerator / denominator + i128::from(numerator % denominator != 0);
        let equity_bps = u64::try_from(rounded).map_err(|_| Reason::Overflow)?;
        Ok(Exposure {
            signed_contracts,
            gross: Money {
                minor: gross_minor,
                currency,
            },
            equity_bps,
            exceeds_limit: gross_minor > policy.max_gross.minor
                || equity_bps > u64::from(policy.max_equity_bps)
                || matches!((margin, floor), (Some(actual), Some(min)) if actual < min),
        })
    }

    match checked(portfolio, policy, change_contracts, now) {
        Ok(exposure) => Assessment::Evaluated(exposure),
        Err(reason) => Assessment::Unknown(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000;

    fn usd(minor: i64) -> Money {
        Money {
            minor,
            currency: *b"USD",
        }
    }

    fn observed<T>(value: T) -> Option<Observed<T>> {
        Some(Observed {
            value,
            origin: Origin::LocalEntry,
            as_of: NOW,
        })
    }

    fn inputs() -> (Portfolio, RiskPolicy) {
        (
            Portfolio {
                instrument: "FUT".into(),
                contracts: observed(2),
                price: observed(usd(100)),
                multiplier: observed(10),
                equity: observed(usd(10_000)),
                available_margin: None,
            },
            RiskPolicy {
                revision: 1,
                max_age_seconds: 10,
                max_gross: usd(3_000),
                max_equity_bps: 3_000,
                min_available_margin: None,
            },
        )
    }

    #[test]
    fn signed_scenario_limits_and_determinism() {
        let (p, policy) = inputs();
        let expected = Assessment::Evaluated(Exposure {
            signed_contracts: -3,
            gross: usd(3_000),
            equity_bps: 3_000,
            exceeds_limit: false,
        });
        assert_eq!(evaluate(&p, &policy, -5, NOW), expected);
        assert_eq!(evaluate(&p, &policy, -5, NOW), expected);
        assert!(matches!(
            evaluate(&p, &policy, -6, NOW),
            Assessment::Evaluated(Exposure {
                exceeds_limit: true,
                ..
            })
        ));
    }

    #[test]
    fn rounded_up_equity_and_limit_boundaries() {
        let (mut p, mut policy) = inputs();
        p.contracts = observed(1);
        p.price = observed(usd(1));
        p.multiplier = observed(1);
        p.equity = observed(usd(30_000));
        policy.max_equity_bps = 0;
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure {
                equity_bps: 1,
                exceeds_limit: true,
                ..
            })
        ));
        policy.max_equity_bps = 1;
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure {
                equity_bps: 1,
                exceeds_limit: false,
                ..
            })
        ));
        p.equity = observed(usd(10_000));
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure { equity_bps: 1, .. })
        ));
    }

    #[test]
    fn freshness_is_inclusive_and_future_is_rejected() {
        let (mut p, policy) = inputs();
        p.price.as_mut().unwrap().as_of = NOW - 10;
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(_)
        ));
        p.price.as_mut().unwrap().as_of -= 1;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Stale(Field::Price))
        );
        p.price.as_mut().unwrap().as_of = NOW + 1;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Future(Field::Price))
        );
        p.contracts.as_mut().unwrap().as_of = i64::MIN;
        assert_eq!(
            evaluate(&p, &policy, 0, i64::MAX),
            Assessment::Unknown(Reason::Stale(Field::Contracts))
        );
        let mut policy = policy;
        policy.max_age_seconds = u64::MAX;
        p.price.as_mut().unwrap().as_of = NOW;
        assert!(matches!(
            evaluate(&p, &policy, 0, i64::MAX),
            Assessment::Evaluated(_)
        ));
    }

    #[test]
    fn missing_is_not_zero_and_required_values_must_be_positive() {
        let (mut p, policy) = inputs();
        p.contracts = None;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Missing(Field::Contracts))
        );
        p.contracts = observed(0);
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure {
                gross: Money { minor: 0, .. },
                ..
            })
        ));
        p.price = None;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Missing(Field::Price))
        );
        p.price = observed(usd(0));
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::Price))
        );
        p.price = observed(usd(1));
        p.multiplier = observed(0);
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::Multiplier))
        );
        p.multiplier = observed(1);
        p.equity = observed(usd(0));
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::Equity))
        );
    }

    #[test]
    fn currencies_and_policy_are_checked() {
        let (mut p, mut policy) = inputs();
        policy.revision = 0;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::PolicyRevision))
        );
        policy.revision = 1;
        policy.max_gross.currency = *b"usd";
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::MaxGross))
        );
        policy.max_gross = usd(-1);
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::MaxGross))
        );
        policy.max_gross = usd(3_000);
        p.price.as_mut().unwrap().value.currency = *b"EUR";
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::MixedUnits(Field::Price))
        );
        p.price.as_mut().unwrap().value.currency = *b"uSD";
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Invalid(Field::Price))
        );
        p.price = observed(usd(1));
        p.equity.as_mut().unwrap().value.currency = *b"EUR";
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::MixedUnits(Field::Equity))
        );
    }

    #[test]
    fn margin_floor_and_optional_margin_are_explicit() {
        let (mut p, mut policy) = inputs();
        policy.min_available_margin = Some(usd(100));
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Missing(Field::AvailableMargin))
        );
        p.available_margin = observed(usd(99));
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure {
                exceeds_limit: true,
                ..
            })
        ));
        p.available_margin = observed(usd(100));
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure {
                exceeds_limit: false,
                ..
            })
        ));
        p.available_margin.as_mut().unwrap().as_of = NOW - 11;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Stale(Field::AvailableMargin))
        );
        policy.min_available_margin = None;
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Stale(Field::AvailableMargin))
        );
        p.available_margin = None;
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(_)
        ));
        policy.min_available_margin = Some(Money {
            minor: 1,
            currency: *b"EUR",
        });
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::MixedUnits(Field::MinAvailableMargin))
        );
    }

    #[test]
    fn checked_arithmetic_covers_extremes() {
        let (mut p, mut policy) = inputs();
        p.contracts = observed(i64::MAX);
        assert_eq!(
            evaluate(&p, &policy, 1, NOW),
            Assessment::Unknown(Reason::Overflow)
        );
        p.contracts = observed(i64::MIN);
        p.price = observed(usd(1));
        p.multiplier = observed(1);
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Overflow)
        );
        assert!(matches!(
            evaluate(&p, &policy, 1, NOW),
            Assessment::Evaluated(exposure)
                if exposure.signed_contracts == -i64::MAX
                    && exposure.equity_bps == i64::MAX as u64
        ));
        p.contracts = observed(i64::MAX);
        p.price = observed(usd(i64::MAX));
        p.multiplier = observed(i64::MAX);
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Overflow)
        );
        p.price = observed(usd(1));
        p.multiplier = observed(1);
        p.equity = observed(usd(1));
        policy.max_gross = usd(i64::MAX);
        assert_eq!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Unknown(Reason::Overflow)
        );
        p.equity = observed(usd(i64::MAX));
        assert!(matches!(
            evaluate(&p, &policy, 0, NOW),
            Assessment::Evaluated(Exposure {
                gross: Money {
                    minor: i64::MAX,
                    ..
                },
                equity_bps: 10_000,
                ..
            })
        ));
    }
}
