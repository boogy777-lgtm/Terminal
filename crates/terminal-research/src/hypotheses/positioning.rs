//! Experimental positioning/price association. This is not a trading signal.

use super::{classify, Definition, PositioningRule, PositioningStudyRule};
use crate::{Dataset, Error, Example, Feature, Scope};
use terminal_analytics::macro_context::{Interval, SeriesKey};
use terminal_analytics::positioning::{latest_run_ordered, window, Gap, Pair, WindowKind};
use terminal_application::Ema;
use terminal_domain::multiscale::MAX_INPUT_BARS;
use terminal_domain::positioning::{Cohort, PositionRow};

/// One confirmed target-price interval. `interval.from` is the price at
/// `interval.start`, and `interval.to` is the price at `interval.end`.
/// The caller must supply genuine endpoint timestamps and source lineage;
/// neither interpolation nor carry-forward across missing prices is permitted.
/// In particular `from` must be the value actually known at the decision, not
/// a later correction backdated to that instant. This cannot be inferred from
/// endpoint values alone: the caller must retain point-in-time price history.
#[derive(Debug, Clone, Copy)]
pub struct PriceInterval {
    pub interval: Interval,
    /// Actual availability of the start price, not its event timestamp.
    pub start_available_at: i64,
}

/// Build examples for the one target in `scope` from exact decision-time joins.
/// Missing, stale, conflicting and gapped positioning windows are omitted.
/// Only new snapshots are used: unchanged snapshots and revisions alone do
/// not represent a new market observation. The target starts at the decision
/// and ends exactly `target_span` later; delayed start prices are omitted.
pub fn dataset(
    scope: Scope,
    revision: String,
    target: &SeriesKey,
    prices: &[PriceInterval],
    rows: &[PositionRow],
    gaps: &[Gap],
    snapshot_as_of: i64,
) -> Result<Dataset, Error> {
    let (rule, study) = match &scope.definition {
        Definition::Positioning(rule) => (rule, None),
        Definition::PositioningStudy(study) => (&study.positioning, Some(study)),
        _ => return Err(Error::Invalid("expected a positioning hypothesis scope")),
    };
    if !scope.valid() || target != &scope.target {
        return Err(Error::Invalid("target lineage outside hypothesis scope"));
    }

    // Sort once; each study cut inspects only its bounded event-time slice.
    let sorted = study.map(|_| {
        let mut selected: Vec<_> = rows
            .iter()
            .filter(|row| row.family == rule.family)
            .cloned()
            .collect();
        selected.sort_unstable_by_key(|row| row.traded_at);
        selected
    });
    let relevant_gaps: Vec<_> = gaps
        .iter()
        .filter(|g| g.family() == &rule.family)
        .cloned()
        .collect();
    let mut previous: Option<Interval> = None;
    let mut examples = Vec::new();
    let mut covered_until = None;
    for price in prices {
        let p = price.interval;
        if p.start >= p.end
            || p.start.checked_add(rule.target_span) != Some(p.end)
            || price.start_available_at < p.start
            || p.available_at < p.end
            || previous.is_some_and(|prev| {
                p.start < prev.end || (p.start == prev.end && p.from != prev.to)
            })
        {
            return Err(Error::Invalid("invalid or inconsistent price intervals"));
        }
        previous = Some(p);
        if p.available_at > snapshot_as_of {
            continue;
        }
        covered_until = Some(p.end);
        // A price received after the decision cannot be used as its baseline.
        if price.start_available_at != p.start {
            continue;
        }
        let Some(start) = p.start.checked_sub(rule.lookback_seconds) else {
            continue;
        };
        let cut_rows = if let Some(sorted) = &sorted {
            let oldest = (i128::from(start) - i128::from(rule.max_age_seconds))
                .max(i128::from(i64::MIN)) as i64;
            let first = sorted.partition_point(|row| row.traded_at < oldest);
            let end = sorted.partition_point(|row| row.traded_at <= p.start);
            if end - first > MAX_INPUT_BARS || relevant_gaps.len() > MAX_INPUT_BARS {
                // Explicitly not ready rather than unbounded per-decision work.
                continue;
            }
            &sorted[first..end]
        } else {
            rows
        };
        let Ok(w) = window(
            cut_rows,
            &rule.family,
            start,
            p.start,
            rule.max_age_seconds,
            if study.is_some() {
                &relevant_gaps
            } else {
                gaps
            },
        ) else {
            continue;
        };
        if w.kind != WindowKind::NewSnapshot {
            continue;
        }
        let delta = match rule.cohort {
            Cohort::PhysicalPerson => w.physical.net,
            Cohort::LegalEntity => w.legal.net,
        };
        let (value, available_at) = if let Some(study) = study {
            let Some(value) = study_value(cut_rows, &relevant_gaps, p.start, rule, study) else {
                continue;
            };
            // Both the observations and the run boundary are as known at
            // this cut. A late partial pair can shorten the seed even when
            // all retained observations were available earlier.
            (value, p.start)
        } else {
            (
                delta as f64,
                pair_available(w.from).max(pair_available(w.to)),
            )
        };
        let score = if rule.inverse { -value } else { value };
        let target_change = rule.target_change.scaled(p.from, p.to)?;
        examples.push(Example {
            feature: Feature {
                event_at: w.to.physical.traded_at,
                available_at,
                decision_at: p.start,
                signal: classify(score, 0.0),
                value,
            },
            target_at: p.end,
            target_available_at: p.available_at,
            outcome: classify(target_change, rule.threshold),
        });
    }
    Ok(Dataset {
        scope,
        revision,
        covered_until,
        examples,
    })
}

// All inputs are selected as known at this particular decision. The history
// starts no earlier than lookback + maximum age, and is additionally capped to
// four periods: the fixed seed is part of this version's definition.
fn study_value(
    rows: &[PositionRow],
    gaps: &[Gap],
    at: i64,
    rule: &PositioningRule,
    study: &PositioningStudyRule,
) -> Option<f64> {
    let mut run = latest_run_ordered(rows, &rule.family, at).peekable();
    let newest = run.peek()?.physical.traded_at;
    let gap_end = gaps
        .iter()
        .filter(|g| g.known_at() <= at && g.start() <= newest)
        .map(Gap::end)
        .max();
    let mut selected = Vec::new();
    for pair in run.take(study.period as usize * 4) {
        if gap_end.is_some_and(|end| pair.physical.traded_at <= end) {
            break;
        }
        let row = match rule.cohort {
            Cohort::PhysicalPerson => pair.physical,
            Cohort::LegalEntity => pair.legal,
        };
        if row.position.net().unsigned_abs() > 1 << 53 {
            break;
        }
        selected.push(row.position.net());
    }
    if selected.len() < study.period as usize {
        return None;
    }
    let mut ema = Ema::new(study.period as usize);
    let mut value = None;
    for net in selected.into_iter().rev() {
        value = ema.update_scalar(net as f64);
    }
    value
}

fn pair_available(pair: Pair<'_>) -> i64 {
    [pair.physical, pair.legal]
        .into_iter()
        .map(|r| {
            r.traded_at
                .max(r.published_at)
                .max(r.received_at)
                .max(r.available_at)
        })
        .max()
        .expect("a pair has two rows")
}
