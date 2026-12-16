use crate::{Dataset, Direction, Error, Example, Feature, Scope};
use terminal_analytics::macro_context::{lagged_pairs, Change, Join, Series, SeriesKey};
use terminal_application::Ema;
use terminal_domain::multiscale::{TimedBar, MAX_PERIOD};
use terminal_domain::positioning::{Cohort, Family};

pub mod positioning;

#[derive(Debug, Clone, PartialEq)]
pub enum Definition {
    EmaTest(EmaRule),
    MacroLeadLag(MacroRule),
    /// Experimental research only; not a production trading signal.
    Positioning(PositioningRule),
    /// Experimental FerroChart EMA of the selected cohort's net position.
    PositioningStudy(PositioningStudyRule),
}

impl Definition {
    pub fn id(&self) -> &'static str {
        match self {
            Self::EmaTest(_) => "H-EMA-TEST",
            Self::MacroLeadLag(_) => "H-MacroLeadLag",
            Self::Positioning(_) => "H-FUTOI-Positioning-v1",
            Self::PositioningStudy(_) => "H-FUTOI-Positioning-EMA-FerroChart-0.8.0-v1",
        }
    }

    pub const VERSION: u32 = 1;
    pub const EMA_VERSION: u32 = 2;

    /// Definition-specific version; legacy profiles retain their original version.
    pub fn version(&self) -> u32 {
        match self {
            Self::EmaTest(_) => Self::EMA_VERSION,
            Self::MacroLeadLag(_) | Self::Positioning(_) | Self::PositioningStudy(_) => {
                Self::VERSION
            }
        }
    }

    pub(crate) fn valid(&self) -> bool {
        match self {
            Self::EmaTest(rule) => {
                (1..=MAX_PERIOD as usize).contains(&rule.period)
                    && rule.zone >= 0
                    && rule.rearm_bars > 0
                    && rule.horizon_bars > 0
            }
            Self::MacroLeadLag(rule) => {
                rule.factor.is_valid()
                    && rule.lag > 0
                    && rule.max_age >= 0
                    && rule.target_span > 0
                    && rule.threshold.is_finite()
                    && rule.threshold >= 0.0
            }
            Self::Positioning(rule) => rule.valid(),
            Self::PositioningStudy(rule) => {
                rule.positioning.valid() && (1..=MAX_PERIOD as u32).contains(&rule.period)
            }
        }
    }

    pub(crate) fn accepts_feature(&self, feature: Feature) -> bool {
        match self {
            Self::EmaTest(_) => {
                feature.decision_at == feature.available_at && feature.signal != Direction::Flat
            }
            Self::MacroLeadLag(rule) => {
                let expected = if rule.inverse {
                    -feature.value
                } else {
                    feature.value
                };
                rule.factor_change.accepts_output(feature.value)
                    && feature.decision_at.saturating_sub(feature.event_at) <= rule.max_age
                    && feature.signal == classify(expected, 0.0)
            }
            Self::Positioning(rule)
            | Self::PositioningStudy(PositioningStudyRule {
                positioning: rule, ..
            }) => {
                let expected = if rule.inverse {
                    -feature.value
                } else {
                    feature.value
                };
                (!matches!(self, Self::PositioningStudy(_))
                    || feature.available_at == feature.decision_at)
                    && i128::from(feature.decision_at) - i128::from(feature.event_at)
                        <= i128::from(rule.max_age_seconds)
                    && feature.signal == classify(expected, 0.0)
            }
        }
    }

    /// Outcome values used for the predeclared hypothesis effect (Down/Flat/Up).
    pub(crate) fn effect_weights(&self) -> [f64; 3] {
        match self {
            Self::EmaTest(_) => [0.0, 0.0, 1.0], // Difference in hold frequencies.
            Self::MacroLeadLag(_) | Self::Positioning(_) | Self::PositioningStudy(_) => {
                [-1.0, 0.0, 1.0]
            } // Signed directions.
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmaRule {
    pub period: usize,
    /// Zone half-width in the normalized price's scaled units.
    pub zone: i64,
    /// Whole bars wholly clear of the zone required before a new attempt.
    pub rearm_bars: usize,
    /// From the contact bar to outcome, counting supplied confirmed bars.
    pub horizon_bars: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MacroRule {
    pub factor: SeriesKey,
    pub factor_change: Change,
    pub target_change: Change,
    pub lag: usize,
    pub max_age: i64,
    /// Required width of a target interval in caller-supplied time units.
    pub target_span: i64,
    /// Magnitude in the output unit of `target_change`.
    pub threshold: f64,
    pub inverse: bool,
}

/// Version 1 uses only the chosen cohort's change in net contracts between
/// two as-known snapshots. Scope binds the target lineage and calendar.
#[derive(Debug, Clone, PartialEq)]
pub struct PositioningRule {
    pub family: Family,
    pub cohort: Cohort,
    pub lookback_seconds: i64,
    pub max_age_seconds: u64,
    pub target_span: i64,
    pub target_change: Change,
    pub threshold: f64,
    pub inverse: bool,
}

impl PositioningRule {
    fn valid(&self) -> bool {
        self.lookback_seconds > 0
            && self.target_span > 0
            && self.threshold.is_finite()
            && self.threshold >= 0.0
    }
}

/// Bounded, freshly seeded EMA on the selected cohort's signed net contracts.
#[derive(Debug, Clone, PartialEq)]
pub struct PositioningStudyRule {
    pub positioning: PositioningRule,
    pub period: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct ObservedBar<'a> {
    pub row: &'a TimedBar,
    pub start_at: i64,
    /// Effective interval end; available_at can be later after finalization.
    pub event_at: i64,
    pub available_at: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct EmaTrial {
    pub example: Example,
    pub first_attempt: bool,
    pub approach_from_above: bool,
    pub broke_on_contact: bool,
    pub ema_reference: f64,
}

/// The hypothesis is that first tests hold more often than repeat tests.
/// Outcome is the confirmed horizon close's side of the frozen contact zone,
/// relative to the approach side. In-zone is a distinct (Flat) outcome.
pub fn ema_trials(bars: &[ObservedBar<'_>], rule: EmaRule) -> Result<Vec<EmaTrial>, Error> {
    if !Definition::EmaTest(rule).valid()
        || bars
            .iter()
            .any(|b| b.start_at >= b.event_at || b.event_at > b.available_at)
        || bars
            .windows(2)
            .any(|w| w[0].event_at > w[1].start_at || w[0].available_at > w[1].available_at)
    {
        return Err(Error::Invalid("EMA rule or bar finalization sequence"));
    }
    let rows: Vec<_> = bars.iter().map(|b| b.row.clone()).collect();
    terminal_analytics::validate_bars(&rows)?;
    let mut ema = Ema::new(rule.period);
    let mut previous = None;
    let (mut side, mut away, mut attempts) = (None, 0usize, 0usize);
    let mut trials = Vec::new();
    for (i, b) in bars.iter().enumerate() {
        let close = b.row.bar.close;
        let anchor = previous;
        previous = ema.update(close);
        let Some(reference) = anchor else { continue };
        if bars[i - 1].available_at > b.start_at {
            // This bar traded before the reference was finalized.
            side = None;
            away = 0;
            attempts = 0;
            continue;
        }
        let (lo, hi) = (reference - rule.zone as f64, reference + rule.zone as f64);
        let high = b.row.bar.high as f64;
        let low = b.row.bar.low as f64;
        if low > hi || high < lo {
            let above = low > hi;
            if side != Some(above) {
                attempts = 0;
                away = 0;
                side = Some(above);
            }
            away += 1;
            continue;
        }
        if let Some(above) = side.filter(|_| away >= rule.rearm_bars) {
            let first = attempts == 0;
            attempts += 1;
            let single_decision = bars
                .get(i + 1)
                .is_none_or(|next| next.available_at > b.available_at);
            if let Some(outcome) = i
                .checked_add(rule.horizon_bars)
                .and_then(|j| bars.get(j))
                .filter(|o| o.event_at > b.available_at && single_decision)
            {
                let classify = |price| match (price > hi, price < lo) {
                    (true, _) if above => Direction::Up,
                    (_, true) if !above => Direction::Up,
                    (true, _) | (_, true) => Direction::Down,
                    _ => Direction::Flat,
                };
                trials.push(EmaTrial {
                    example: Example {
                        feature: Feature {
                            event_at: b.event_at,
                            available_at: b.available_at,
                            decision_at: b.available_at,
                            signal: if first {
                                Direction::Up
                            } else {
                                Direction::Down
                            },
                            value: (if above { low } else { high }) - reference,
                        },
                        target_at: outcome.event_at,
                        target_available_at: outcome.available_at,
                        outcome: classify(outcome.row.bar.close as f64),
                    },
                    first_attempt: first,
                    approach_from_above: above,
                    broke_on_contact: classify(close as f64) == Direction::Down,
                    ema_reference: reference,
                });
            }
        }
        away = 0;
    }
    Ok(trials)
}

pub fn ema_dataset(
    scope: Scope,
    revision: String,
    bars: &[ObservedBar<'_>],
) -> Result<Dataset, Error> {
    let Definition::EmaTest(rule) = scope.definition else {
        return Err(Error::Invalid("expected an EMA hypothesis scope"));
    };
    let examples = ema_trials(bars, rule)?
        .into_iter()
        .map(|t| t.example)
        .collect();
    let covered_until = bars
        .len()
        .checked_sub(rule.horizon_bars)
        .and_then(|n| n.checked_sub(1))
        .and_then(|last| bars[last].available_at.checked_add(1));
    Ok(Dataset {
        scope,
        revision,
        covered_until,
        examples,
    })
}

/// Measures an explicitly selected sign/lag, not a search across lags.
/// R08 factor revisions or an undeclared proxy cannot populate the dataset.
pub fn macro_dataset(
    scope: Scope,
    revision: String,
    target: Series<'_>,
    factor: Series<'_>,
    snapshot_as_of: i64,
) -> Result<Dataset, Error> {
    let Definition::MacroLeadLag(rule) = &scope.definition else {
        return Err(Error::Invalid("expected a macro hypothesis scope"));
    };
    if !scope.valid()
        || target.key != &scope.target
        || target.change != rule.target_change
        || factor.key != &rule.factor
        || factor.change != rule.factor_change
    {
        return Err(Error::Invalid(
            "series lineage or transformation outside hypothesis scope",
        ));
    }
    let rows = lagged_pairs(
        target,
        factor,
        Join {
            expected_factor: &rule.factor,
            lag: rule.lag,
            max_age: rule.max_age,
            as_of: snapshot_as_of,
        },
    )?;
    let mut examples = Vec::with_capacity(rows.len());
    for row in rows {
        if row.target_end.checked_sub(row.target_start) != Some(rule.target_span) {
            return Err(Error::Invalid(
                "return interval does not match the target horizon",
            ));
        }
        let score = if rule.inverse {
            -row.factor
        } else {
            row.factor
        };
        examples.push(Example {
            feature: Feature {
                event_at: row.factor_event_at,
                available_at: row.factor_available_at,
                decision_at: row.target_start,
                signal: classify(score, 0.0),
                value: row.factor,
            },
            target_at: row.target_end,
            target_available_at: row.target_available_at,
            outcome: classify(row.target, rule.threshold),
        });
    }
    let covered_until = target
        .intervals
        .iter()
        .filter(|row| row.available_at <= snapshot_as_of)
        .map(|row| row.end)
        .max();
    Ok(Dataset {
        scope,
        revision,
        covered_until,
        examples,
    })
}

fn classify(change: f64, threshold: f64) -> Direction {
    if change > threshold {
        Direction::Up
    } else if change < -threshold {
        Direction::Down
    } else {
        Direction::Flat
    }
}
