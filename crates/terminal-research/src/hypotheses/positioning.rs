//! Experimental positioning/price association. This is not a trading signal.

use super::{classify, Definition};
use crate::{Dataset, Error, Example, Feature, Scope};
use terminal_analytics::macro_context::{Interval, SeriesKey};
use terminal_analytics::positioning::{window, Gap, Pair, WindowKind};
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
    let Definition::Positioning(rule) = &scope.definition else {
        return Err(Error::Invalid("expected a positioning hypothesis scope"));
    };
    if !scope.valid() || target != &scope.target {
        return Err(Error::Invalid("target lineage outside hypothesis scope"));
    }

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
        let Ok(w) = window(
            rows,
            &rule.family,
            start,
            p.start,
            rule.max_age_seconds,
            gaps,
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
        let value = delta as f64;
        let score = if rule.inverse { -value } else { value };
        let available_at = pair_available(w.from).max(pair_available(w.to));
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
