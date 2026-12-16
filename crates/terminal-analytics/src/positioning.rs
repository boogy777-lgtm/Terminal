//! Point-in-time futures-family stocks, not trade flows or unique-person totals.
//!
//! `as_known` scans the supplied rows in O(n) time and O(1) additional memory.
//! The caller supplies known event-time coverage gaps and the adapter's observed
//! `available_at`; neither a delay profile nor historical completeness is guessed.

use terminal_domain::positioning::{Cohort, Family, Position, PositionRow};

/// Formula, revision-selection, pairing and quality policy implemented here.
pub const METRICS_VERSION: u32 = 1;
pub const MAX_INTERVAL_SECONDS: i64 = 360;

/// An exact ratio. Denominators are strictly positive; no floating-point rounding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ratio {
    pub numerator: i128,
    pub denominator: i128,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MissingReason {
    ZeroDenominator,
}

pub type Measurement = Result<Ratio, MissingReason>;

fn ratio(numerator: i128, denominator: i128) -> Measurement {
    if denominator > 0 {
        Ok(Ratio {
            numerator,
            denominator,
        })
    } else {
        Err(MissingReason::ZeroDenominator)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Metrics {
    pub net: i64,
    pub long: i64,
    pub short: i128,
    pub gross: i128,
    pub long_persons: i64,
    pub short_persons: i64,
    pub imbalance: Measurement,
    pub long_share: Measurement,
    pub average_long: Measurement,
    pub average_short: Measurement,
}

pub fn metrics(position: &Position) -> Metrics {
    let long = i128::from(position.long());
    let short = position.short();
    let gross = long + short;
    Metrics {
        net: position.net(),
        long: position.long(),
        short,
        gross,
        long_persons: position.long_persons(),
        short_persons: position.short_persons(),
        imbalance: ratio(i128::from(position.net()), gross),
        long_share: ratio(long, gross),
        average_long: ratio(long, i128::from(position.long_persons())),
        average_short: ratio(short, i128::from(position.short_persons())),
    }
}

/// Inclusive event-time interval of known incomplete coverage, for one family.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Gap {
    family: Family,
    start: i64,
    end: i64,
    known_at: i64,
}

impl Gap {
    /// `known_at` is the UTC instant when incomplete coverage was discovered.
    pub fn new(family: Family, start: i64, end: i64, known_at: i64) -> Option<Self> {
        (start <= end).then_some(Self {
            family,
            start,
            end,
            known_at,
        })
    }
    pub fn family(&self) -> &Family {
        &self.family
    }
    pub fn start(&self) -> i64 {
        self.start
    }
    pub fn end(&self) -> i64 {
        self.end
    }
    pub fn known_at(&self) -> i64 {
        self.known_at
    }
}

fn has_gap(gaps: &[Gap], family: &Family, start: i128, end: i128, at: i64) -> bool {
    gaps.iter().any(|g| {
        &g.family == family
            && g.known_at <= at
            && i128::from(g.start) <= end
            && i128::from(g.end) >= start
    })
}

/// Two matching observations, with the original metadata retained for audit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pair<'a> {
    pub physical: &'a PositionRow,
    pub legal: &'a PositionRow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Quality {
    Missing,
    Conflict,
    Gap,
    Stale,
}

fn observed_at(row: &PositionRow) -> i64 {
    row.available_at
        .max(row.received_at)
        .max(row.published_at)
        .max(row.traded_at)
}

// Exhaustive destructuring makes any new row field require an explicit choice.
fn same_content(left: &PositionRow, right: &PositionRow) -> bool {
    let PositionRow {
        family,
        cohort,
        session,
        sequence,
        traded_at,
        published_at,
        session_date,
        received_at: _,
        available_at: _,
        position,
    } = left;
    family == &right.family
        && cohort == &right.cohort
        && session == &right.session
        && sequence == &right.sequence
        && traded_at == &right.traded_at
        && published_at == &right.published_at
        && session_date == &right.session_date
        && position == &right.position
}

// Keep only the latest observed version, marking equal-observation disagreement.
#[derive(Default)]
struct Candidate<'a> {
    row: Option<&'a PositionRow>,
    conflict: bool,
}

impl<'a> Candidate<'a> {
    fn add(&mut self, row: &'a PositionRow) {
        match self.row {
            None => self.row = Some(row),
            Some(old) if observed_at(row) > observed_at(old) => {
                self.row = Some(row);
                self.conflict = false;
            }
            Some(old) if observed_at(row) == observed_at(old) => {
                if !same_content(row, old) {
                    self.conflict = true;
                } else if (row.received_at, row.available_at) < (old.received_at, old.available_at)
                {
                    // Same exposed content: retain the earliest receipt, independent of input order.
                    self.row = Some(row);
                }
            }
            _ => {}
        }
    }
}

/// Integration call: `as_known(&rows, &family, price_time, max_age_seconds, &gaps)`.
///
/// Only rows whose trade, publication, receipt and availability are all at or
/// before `at` are visible. Select the greatest visible `traded_at` *before*
/// pairing; a latest partial snapshot never falls back to an older complete one.
/// Within that trade time the most recently observable revision per cohort wins
/// (the maximum of all four clocks); distinct content at the same time conflicts.
/// Identical content at the same exposure retains the earliest receipt, then
/// the earliest availability. Pairing requires a known session date on both
/// rows and exact agreement on session, date, sequence, trade time and
/// publication time.
/// Age is measured from trade time, not publication or receipt. Gaps are
/// inclusive event-time intervals filtered by their own `known_at`.
/// Gap takes precedence over other quality results.
pub fn as_known<'a>(
    rows: &'a [PositionRow],
    family: &Family,
    at: i64,
    max_age_seconds: u64,
    gaps: &[Gap],
) -> Result<Pair<'a>, Quality> {
    let mut latest = None;
    let mut physical = Candidate::default();
    let mut legal = Candidate::default();
    for row in rows
        .iter()
        .filter(|r| &r.family == family && observed_at(r) <= at)
    {
        if latest.is_none_or(|t| row.traded_at > t) {
            latest = Some(row.traded_at);
            physical = Candidate::default();
            legal = Candidate::default();
        }
        if latest == Some(row.traded_at) {
            match row.cohort {
                Cohort::PhysicalPerson => physical.add(row),
                Cohort::LegalEntity => legal.add(row),
            }
        }
    }
    let gap_start = latest
        .map(i128::from)
        .unwrap_or(i128::from(at) - i128::from(max_age_seconds));
    if has_gap(gaps, family, gap_start, i128::from(at), at) {
        return Err(Quality::Gap);
    }
    if physical.conflict || legal.conflict {
        return Err(Quality::Conflict);
    }
    let (physical, legal) = match (physical.row, legal.row) {
        (Some(p), Some(l)) => (p, l),
        _ => return Err(Quality::Missing),
    };
    if physical.session_date.is_none() || legal.session_date.is_none() {
        return Err(Quality::Missing);
    }
    if physical.session != legal.session
        || physical.sequence != legal.sequence
        || physical.session_date != legal.session_date
        || physical.published_at != legal.published_at
    {
        return Err(Quality::Conflict);
    }
    if i128::from(at) - i128::from(physical.traded_at) > i128::from(max_age_seconds) {
        return Err(Quality::Stale);
    }
    Ok(Pair { physical, legal })
}

/// Change in a stock, never a count of trades or people newly entering a side.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Delta {
    pub net: i128,
    pub long: i128,
    pub short: i128,
    pub long_persons: i128,
    pub short_persons: i128,
}

fn delta(old: &Position, new: &Position) -> Delta {
    Delta {
        net: i128::from(new.net()) - i128::from(old.net()),
        long: i128::from(new.long()) - i128::from(old.long()),
        short: new.short() - old.short(),
        long_persons: i128::from(new.long_persons()) - i128::from(old.long_persons()),
        short_persons: i128::from(new.short_persons()) - i128::from(old.short_persons()),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowKind {
    NewSnapshot,
    SameSnapshot,
    RevisionOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window<'a> {
    pub from: Pair<'a>,
    pub to: Pair<'a>,
    pub elapsed_seconds: i128,
    pub kind: WindowKind,
    pub physical: Delta,
    pub legal: Delta,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowError {
    InvalidRange,
    Start(Quality),
    End(Quality),
    Gap,
}

/// Rows ordered by trade time. Keep a visible partial pair as a barrier;
/// a future revision cannot create a gap in either direction of traversal.
pub fn pairs_as_known<'a>(
    rows: &'a [PositionRow],
    family: &'a Family,
    at: i64,
) -> impl DoubleEndedIterator<Item = Result<Pair<'a>, Quality>> {
    rows.chunk_by(|a, b| a.traded_at == b.traded_at)
        .filter(move |g| {
            g.iter()
                .any(|r| &r.family == family && observed_at(r) <= at)
        })
        .map(move |g| as_known(g, family, at, u64::MAX, &[]))
}

/// Newest-first contiguous suffix at one cut. `rows` must be ordered by trade
/// time, as for `pairs_as_known`; traversal stops at the first quality or
/// session/calendar barrier.
pub fn latest_run_ordered<'a>(
    rows: &'a [PositionRow],
    family: &'a Family,
    at: i64,
) -> impl Iterator<Item = Pair<'a>> {
    pairs_as_known(rows, family, at)
        .rev()
        .scan(None, |newer: &mut Option<Pair<'a>>, pair| {
            let pair = pair.ok()?;
            let current = pair.physical;
            if let Some(newer) = newer.as_ref().map(|p| p.physical) {
                if newer.session != current.session
                    || newer.session_date != current.session_date
                    || newer.traded_at.abs_diff(current.traded_at) > MAX_INTERVAL_SECONDS as u64
                {
                    return None;
                }
            }
            *newer = Some(pair);
            Some(pair)
        })
        .fuse()
}

/// Contiguous suffix for retrospective indicators, as known at a single cut.
pub fn latest_run<'a>(rows: &'a mut [PositionRow], family: &'a Family, at: i64) -> Vec<Pair<'a>> {
    rows.sort_unstable_by_key(|r| r.traded_at);
    let mut run: Vec<_> = latest_run_ordered(rows, family, at).collect();
    run.reverse();
    run
}

/// Compare last admissible stocks at two query times; the elapsed duration is
/// between actual snapshots, not the requested endpoints. Both joins use only
/// data known at their own endpoint, so later revisions cannot leak backwards.
/// Deltas are changes in as-known values and may include subsequent corrections;
/// `RevisionOnly` distinguishes a correction from a new market snapshot.
pub fn window<'a>(
    rows: &'a [PositionRow],
    family: &Family,
    start: i64,
    end: i64,
    max_age_seconds: u64,
    gaps: &[Gap],
) -> Result<Window<'a>, WindowError> {
    if start > end {
        return Err(WindowError::InvalidRange);
    }
    let from = as_known(rows, family, start, max_age_seconds, gaps).map_err(WindowError::Start)?;
    let to = as_known(rows, family, end, max_age_seconds, gaps).map_err(WindowError::End)?;
    let from_time = i128::from(from.physical.traded_at);
    let to_time = i128::from(to.physical.traded_at);
    if has_gap(gaps, family, from_time, to_time, end) {
        return Err(WindowError::Gap);
    }
    Ok(Window {
        from,
        to,
        elapsed_seconds: to_time - from_time,
        kind: if from_time != to_time {
            WindowKind::NewSnapshot
        } else if same_content(from.physical, to.physical) && same_content(from.legal, to.legal) {
            WindowKind::SameSnapshot
        } else {
            WindowKind::RevisionOnly
        },
        physical: delta(&from.physical.position, &to.physical.position),
        legal: delta(&from.legal.position, &to.legal.position),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_domain::identity::TradingDate;

    fn row(cohort: Cohort, traded: i64, long: i64, short: i64) -> PositionRow {
        PositionRow {
            family: Family::new("Si").unwrap(),
            cohort,
            session: 7,
            sequence: 10,
            traded_at: traded,
            published_at: traded + 1,
            session_date: Some(TradingDate::new("2026-12-15").unwrap()),
            received_at: traded + 2,
            available_at: traded + 3,
            position: Position::new(long + short, long, short, 2, 1).unwrap(),
        }
    }

    fn pair(traded: i64) -> Vec<PositionRow> {
        vec![
            row(Cohort::PhysicalPerson, traded, 10, -4),
            row(Cohort::LegalEntity, traded, 4, -10),
        ]
    }

    #[test]
    fn ordered_reverse_suffix_matches_sorting_wrapper_and_stops_at_barriers() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(10);
        rows.extend(pair(20));
        rows.push(row(Cohort::PhysicalPerson, 30, 10, -4));
        rows.extend(pair(40));
        let ordered: Vec<_> = latest_run_ordered(&rows, &family, 50)
            .map(|pair| pair.physical.traded_at)
            .collect();
        assert_eq!(ordered, [40]);
        rows.reverse();
        let wrapped: Vec<_> = latest_run(&mut rows, &family, 50)
            .into_iter()
            .map(|pair| pair.physical.traded_at)
            .collect();
        assert_eq!(wrapped, [40]);

        // The partial pair is in the future at this cut, not a barrier.
        let ordered: Vec<_> = latest_run_ordered(&rows, &family, 23)
            .map(|pair| pair.physical.traded_at)
            .collect();
        assert_eq!(ordered, [20, 10]);
    }

    #[test]
    fn exact_metrics_and_missing_denominators() {
        let p = Position::new(-1, i64::MAX, i64::MIN, 0, i64::MAX).unwrap();
        let m = metrics(&p);
        assert_eq!(m.gross, i128::from(i64::MAX) * 2 + 1);
        assert_eq!(
            m.imbalance,
            Ok(Ratio {
                numerator: -1,
                denominator: m.gross
            })
        );
        assert_eq!(m.average_long, Err(MissingReason::ZeroDenominator));
        assert_eq!(
            m.average_short,
            Ok(Ratio {
                numerator: i128::from(i64::MAX) + 1,
                denominator: i128::from(i64::MAX),
            })
        );
        let zero = metrics(&Position::new(0, 0, 0, 0, 0).unwrap());
        assert_eq!(zero.imbalance, Err(MissingReason::ZeroDenominator));
        assert_eq!(zero.long_share, Err(MissingReason::ZeroDenominator));
        assert_eq!(zero.average_short, Err(MissingReason::ZeroDenominator));
    }

    #[test]
    fn as_known_respects_all_clocks_family_and_max_age() {
        let family = Family::new("Si").unwrap();
        let rows = pair(100);
        assert_eq!(
            as_known(&rows, &family, 102, 100, &[]),
            Err(Quality::Missing)
        );
        assert!(as_known(&rows, &family, 103, 3, &[]).is_ok());
        assert_eq!(as_known(&rows, &family, 104, 3, &[]), Err(Quality::Stale));
        assert_eq!(
            as_known(&rows, &Family::new("SI").unwrap(), 103, 3, &[]),
            Err(Quality::Missing)
        );
        for clock in 0..3 {
            let mut rows = pair(100);
            match clock {
                0 => rows[0].published_at = 110,
                1 => rows[0].received_at = 110,
                _ => rows[0].available_at = 110,
            }
            assert_eq!(
                as_known(&rows, &family, 103, 100, &[]),
                Err(Quality::Missing)
            );
        }
    }

    #[test]
    fn partial_latest_and_incoherent_pair_never_fallback() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        rows.push(row(Cohort::PhysicalPerson, 110, 11, -4));
        assert_eq!(
            as_known(&rows, &family, 113, 100, &[]),
            Err(Quality::Missing)
        );
        rows.push(row(Cohort::LegalEntity, 110, 4, -11));
        for mismatch in 0..4 {
            let mut candidate = rows.clone();
            match mismatch {
                0 => candidate[3].session += 1,
                1 => candidate[3].sequence += 1,
                2 => candidate[3].session_date = Some(TradingDate::new("2026-12-14").unwrap()),
                _ => candidate[3].published_at += 1,
            }
            assert_eq!(
                as_known(&candidate, &family, 114, 100, &[]),
                Err(Quality::Conflict)
            );
        }
    }

    #[test]
    fn missing_session_date_rejects_latest_pair_without_fallback() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        rows.extend(pair(110));
        for missing in [[true, false], [false, true], [true, true]] {
            let mut candidate = rows.clone();
            if missing[0] {
                candidate[2].session_date = None;
            }
            if missing[1] {
                candidate[3].session_date = None;
            }
            assert!(as_known(&candidate, &family, 109, 100, &[]).is_ok());
            assert_eq!(
                as_known(&candidate, &family, 113, 100, &[]),
                Err(Quality::Missing)
            );
        }
    }

    #[test]
    fn revisions_are_point_in_time_deduplicated_and_order_independent() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        rows.push(rows[0].clone());
        let mut revision = rows[0].clone();
        revision.available_at = 110;
        revision.received_at = 110;
        revision.position = Position::new(16, 20, -4, 2, 1).unwrap();
        rows.push(revision.clone());
        assert_eq!(
            as_known(&rows, &family, 109, 100, &[])
                .unwrap()
                .physical
                .position
                .net(),
            6
        );
        assert_eq!(
            as_known(&rows, &family, 110, 100, &[])
                .unwrap()
                .physical
                .position
                .net(),
            16
        );
        rows.reverse();
        assert_eq!(
            as_known(&rows, &family, 110, 100, &[])
                .unwrap()
                .physical
                .position
                .net(),
            16
        );
        revision.position = Position::new(26, 30, -4, 2, 1).unwrap();
        rows.push(revision);
        assert_eq!(
            as_known(&rows, &family, 110, 100, &[]),
            Err(Quality::Conflict)
        );
        let mut resolved = rows[0].clone();
        resolved.available_at = 111;
        resolved.received_at = 111;
        rows.push(resolved);
        assert!(as_known(&rows, &family, 111, 100, &[]).is_ok());
    }

    #[test]
    fn same_delay_gate_deduplicates_by_content_and_retains_earliest_receipt() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        rows[0].received_at = 104;
        rows[0].available_at = 110;
        rows[1].available_at = 110;
        let mut duplicate = rows[0].clone();
        duplicate.received_at = 108;
        rows.push(duplicate);
        assert_eq!(
            as_known(&rows, &family, 109, 100, &[]),
            Err(Quality::Missing)
        );
        for _ in 0..2 {
            let selected = as_known(&rows, &family, 110, 100, &[]).unwrap();
            assert_eq!(selected.physical.received_at, 104);
            assert_eq!(selected.physical.available_at, 110);
            rows.reverse();
        }

        // Same receipt and effective exposure, but different declared availability.
        rows[0].received_at = 110;
        rows[0].available_at = 104;
        rows[2].received_at = 110;
        rows[2].available_at = 105;
        for _ in 0..2 {
            let selected = as_known(&rows, &family, 110, 100, &[]).unwrap();
            assert_eq!(selected.physical.received_at, 110);
            assert_eq!(selected.physical.available_at, 104);
            rows.reverse();
        }
    }

    #[test]
    fn unchanged_later_fetch_is_not_a_revision() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        let mut physical_fetch = rows[0].clone();
        physical_fetch.received_at = 110;
        let mut legal_fetch = rows[1].clone();
        legal_fetch.available_at = 110;
        rows.extend([physical_fetch, legal_fetch]);

        let w = window(&rows, &family, 103, 110, 100, &[]).unwrap();
        assert_eq!(w.kind, WindowKind::SameSnapshot);
        assert_eq!(w.elapsed_seconds, 0);
        assert_eq!(w.physical.net, 0);
        assert_eq!(w.legal.net, 0);
        assert_eq!(w.from.physical.received_at, 102);
        assert_eq!(w.to.physical.received_at, 110);
        assert_eq!(w.from.legal.available_at, 103);
        assert_eq!(w.to.legal.available_at, 110);
    }

    #[test]
    fn equal_exposure_conflicts_and_late_reversion_resolves_in_any_order() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        let mut revision = rows[0].clone();
        revision.received_at = 105;
        revision.available_at = 110;
        revision.position = Position::new(16, 20, -4, 2, 1).unwrap();
        let mut conflicting = revision.clone();
        conflicting.received_at = 108;
        conflicting.position = Position::new(26, 30, -4, 2, 1).unwrap();
        let mut reversion = rows[0].clone();
        reversion.received_at = 111;
        reversion.available_at = 111;
        rows.extend([revision, conflicting, reversion]);
        for _ in 0..2 {
            assert_eq!(
                as_known(&rows, &family, 110, 100, &[]),
                Err(Quality::Conflict)
            );
            let selected = as_known(&rows, &family, 111, 100, &[]).unwrap();
            assert_eq!(selected.physical.position.net(), 6);
            assert_eq!(selected.physical.received_at, 111);
            rows.reverse();
        }
    }

    #[test]
    fn content_comparison_excludes_only_observation_clocks() {
        let original = row(Cohort::PhysicalPerson, 100, 10, -4);
        let mut changed = original.clone();
        changed.received_at += 1;
        changed.available_at += 1;
        assert!(same_content(&original, &changed));
        for field in 0..8 {
            let mut changed = original.clone();
            match field {
                0 => changed.family = Family::new("other").unwrap(),
                1 => changed.cohort = Cohort::LegalEntity,
                2 => changed.session += 1,
                3 => changed.sequence += 1,
                4 => changed.traded_at += 1,
                5 => changed.published_at += 1,
                6 => changed.session_date = Some(TradingDate::new("2026-12-14").unwrap()),
                _ => changed.position = Position::new(16, 20, -4, 2, 1).unwrap(),
            }
            assert!(!same_content(&original, &changed), "field {field}");
        }
    }

    #[test]
    fn gaps_are_explicit_scoped_and_window_reports_elapsed() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        rows.extend(pair(120));
        rows[2].position = Position::new(16, 20, -4, 4, 1).unwrap();
        let result = window(&rows, &family, 105, 130, 100, &[]).unwrap();
        assert_eq!(result.elapsed_seconds, 20);
        assert_eq!(result.kind, WindowKind::NewSnapshot);
        assert_eq!(result.physical.net, 10);
        assert_eq!(result.physical.long_persons, 2);
        assert_eq!(result.legal.net, 0);
        let gap = Gap::new(family.clone(), 110, 115, 120).unwrap();
        assert_eq!(
            window(&rows, &family, 105, 130, 100, &[gap]),
            Err(WindowError::Gap)
        );
        let gap = Gap::new(family.clone(), 125, 125, 130).unwrap();
        assert_eq!(
            as_known(&rows, &family, 130, 100, &[gap]),
            Err(Quality::Gap)
        );
        let gap = Gap::new(Family::new("other").unwrap(), 125, 125, 130).unwrap();
        assert!(as_known(&rows, &family, 130, 100, &[gap]).is_ok());
        assert!(Gap::new(family.clone(), 2, 1, 0).is_none());
        assert_eq!(
            window(&rows, &family, 2, 1, 100, &[]),
            Err(WindowError::InvalidRange)
        );
    }

    #[test]
    fn extreme_times_do_not_overflow() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(0);
        for row in &mut rows {
            row.traded_at = i64::MIN;
            row.published_at = i64::MIN;
            row.received_at = i64::MIN;
            row.available_at = i64::MIN;
        }
        assert!(as_known(&rows, &family, i64::MAX, u64::MAX, &[]).is_ok());
        assert_eq!(
            as_known(&rows, &family, i64::MAX, u64::MAX - 1, &[]),
            Err(Quality::Stale)
        );
    }

    #[test]
    fn late_gap_and_receipt_do_not_leak_backwards() {
        let family = Family::new("Si").unwrap();
        let mut rows = pair(100);
        let gaps = [Gap::new(family.clone(), 100, 105, 110).unwrap()];
        assert!(as_known(&rows, &family, 109, 100, &gaps).is_ok());
        assert_eq!(as_known(&rows, &family, 110, 100, &gaps), Err(Quality::Gap));
        let mut revision = rows[0].clone();
        revision.available_at = 104;
        revision.received_at = 110;
        revision.position = Position::new(16, 20, -4, 2, 1).unwrap();
        rows.push(revision);
        assert_eq!(
            as_known(&rows, &family, 109, 100, &[])
                .unwrap()
                .physical
                .position
                .net(),
            6
        );
        assert_eq!(
            as_known(&rows, &family, 110, 100, &[])
                .unwrap()
                .physical
                .position
                .net(),
            16
        );
        let w = window(&rows, &family, 109, 110, 100, &[]).unwrap();
        assert_eq!(w.kind, WindowKind::RevisionOnly);
        assert_eq!(w.elapsed_seconds, 0);
        assert_eq!(w.physical.net, 10);
    }
}
