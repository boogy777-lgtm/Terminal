//! Bounded, point-in-time history of paired positioning stocks.
use terminal_analytics::positioning::as_known;
use terminal_analytics::positioning_graph::{Comparison, PositionPlan};
use terminal_domain::identity::TradingDate;
use terminal_domain::positioning::{availability, Cohort, Family, Position, PositionRow};

pub const MAX_POSITION_ROWS: usize = 1_000;
const GRAPH_BUDGET_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct InputRow {
    pub family: String,
    pub physical: bool,
    pub session: i64,
    pub sequence: i64,
    pub traded_at: i64,
    pub published_at: i64,
    pub session_date: Option<String>,
    pub received_at: i64,
    pub net: i64,
    pub long_contracts: i64,
    pub signed_short: i64,
    pub long_persons: i64,
    pub short_persons: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Side {
    pub long_contracts: i64,
    pub short_contracts: i64,
    pub long_persons: i64,
    pub short_persons: i64,
    pub net: i64,
    pub delta: Option<i64>,
    pub imbalance: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub traded_at: i64,
    pub available_at: i64,
    pub session_date: String,
    pub gap_before: bool,
    pub physical: Side,
    pub legal: Side,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub family: String,
    pub points: Vec<Point>,
    pub missing: i32,
    pub stale: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TooManyRows,
    InvalidFamily,
    FamilyMismatch,
    InvalidPolicy,
    InvalidClock,
    InvalidDate,
    MultipleTradingDays,
    InvalidPosition,
    Overflow,
    Graph,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

/// All clocks are UTC Unix seconds. Rows not yet available at `known_at`
/// cannot create points, missing groups, gaps, or stale latest observations.
pub fn analyze_positions(
    family: String,
    rows: Vec<InputRow>,
    known_at: i64,
    delay_seconds: i64,
    max_age_seconds: i64,
) -> Result<Series, Error> {
    if rows.len() > MAX_POSITION_ROWS {
        return Err(Error::TooManyRows);
    }
    let family_key = Family::new(&family).map_err(|_| Error::InvalidFamily)?;
    if delay_seconds < 0 || max_age_seconds < 0 {
        return Err(Error::InvalidPolicy);
    }

    let mut visible = Vec::with_capacity(rows.len());
    for row in rows {
        if row.family != family {
            return Err(Error::FamilyMismatch);
        }
        if row.traded_at > row.published_at || row.published_at > row.received_at {
            return Err(Error::InvalidClock);
        }
        let available_at = availability(row.published_at, row.received_at, delay_seconds)
            .ok_or(Error::InvalidClock)?;
        if available_at > known_at {
            continue;
        }
        let session_date = row
            .session_date
            .map(|date| TradingDate::new(&date).map_err(|_| Error::InvalidDate))
            .transpose()?;
        let position = Position::new(
            row.net,
            row.long_contracts,
            row.signed_short,
            row.long_persons,
            row.short_persons,
        )
        .map_err(|_| Error::InvalidPosition)?;
        visible.push(PositionRow {
            family: family_key.clone(),
            cohort: if row.physical {
                Cohort::PhysicalPerson
            } else {
                Cohort::LegalEntity
            },
            session: row.session,
            sequence: row.sequence,
            traded_at: row.traded_at,
            published_at: row.published_at,
            session_date,
            received_at: row.received_at,
            available_at,
            position,
        });
    }
    visible.sort_unstable_by_key(|row| row.traded_at);
    // The adapter bounds the civil date. An evening session can already
    // belong to the next trading date (including the next business week).
    if let (Some(first), Some(last)) = (visible.first(), visible.last()) {
        if last.traded_at.abs_diff(first.traded_at) >= 86_400 {
            return Err(Error::MultipleTradingDays);
        }
    }

    let mut plan = PositionPlan::compile(GRAPH_BUDGET_BYTES).map_err(|_| Error::Graph)?;
    let mut points: Vec<Point> = Vec::with_capacity(visible.len() / 2);
    let mut missing = 0_i32;
    let mut pending_gap = false;
    let mut previous_session = None;
    let mut sequence = 1_u64;
    for group in visible.chunk_by(|a, b| a.traded_at == b.traded_at) {
        let Ok(pair) = as_known(group, &family_key, known_at, u64::MAX, &[]) else {
            missing += 1;
            pending_gap = true;
            continue;
        };
        let traded_at = pair.physical.traded_at;
        let date = pair
            .physical
            .session_date
            .as_ref()
            .expect("as_known requires a date")
            .as_str();
        let previous = points.last();
        let session = (pair.physical.session, date);
        let interrupted = pending_gap || previous_session.is_some_and(|last| last != session);
        previous_session = Some(session);
        let mut review = |position: &Position, prior: fn(&Point) -> i64| {
            let window = Comparison {
                at: traded_at,
                previous: previous.map(|p| (p.traded_at, prior(p))),
                interrupted,
            };
            let reading = plan
                .review(sequence, position, window)
                .map_err(|_| Error::Graph)?;
            sequence += 1;
            let side = Side {
                long_contracts: position.long(),
                short_contracts: i64::try_from(position.short()).map_err(|_| Error::Overflow)?,
                long_persons: position.long_persons(),
                short_persons: position.short_persons(),
                net: reading.net,
                delta: reading.delta,
                imbalance: reading.imbalance,
            };
            Ok::<_, Error>((side, reading.gap_before))
        };
        let (physical, gap_before) = review(&pair.physical.position, |p| p.physical.net)?;
        let (legal, _) = review(&pair.legal.position, |p| p.legal.net)?;
        points.push(Point {
            traded_at,
            available_at: pair.physical.available_at.max(pair.legal.available_at),
            session_date: date.to_owned(),
            gap_before,
            physical,
            legal,
        });
        pending_gap = false;
    }
    let stale = pending_gap
        || points.last().is_none_or(|point| {
            i128::from(known_at) - i128::from(point.traded_at) > i128::from(max_age_seconds)
        });
    Ok(Series {
        family,
        points,
        missing,
        stale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(time: i64, physical: bool, net: i64) -> InputRow {
        InputRow {
            family: "Si".into(),
            physical,
            session: 1,
            sequence: time,
            traded_at: time,
            published_at: time + 1,
            session_date: Some("2026-12-15".into()),
            received_at: time + 2,
            net,
            long_contracts: net,
            signed_short: 0,
            long_persons: 1,
            short_persons: 0,
        }
    }

    fn pair(time: i64, net: i64) -> Vec<InputRow> {
        vec![row(time, true, net), row(time, false, net)]
    }

    fn analyze(rows: Vec<InputRow>, now: i64, delay: i64, age: i64) -> Result<Series, Error> {
        analyze_positions("Si".into(), rows, now, delay, age)
    }

    #[test]
    fn unsorted_pairs_are_chronological_with_stock_deltas() {
        let mut rows = pair(200, 8);
        rows.extend(pair(100, 5));
        let report = analyze(rows, 205, 0, 100).unwrap();
        assert_eq!(
            report
                .points
                .iter()
                .map(|p| p.traded_at)
                .collect::<Vec<_>>(),
            vec![100, 200]
        );
        assert_eq!(report.points[0].physical.delta, None);
        assert_eq!(report.points[1].physical.delta, Some(3));
        assert_eq!(report.points[1].legal.net, 8);
        assert!(!report.stale);
    }

    #[test]
    fn rejects_other_families_and_multiple_days() {
        let mut rows = pair(100, 1);
        rows[1].family = "RI".into();
        assert_eq!(analyze(rows, 200, 0, 100), Err(Error::FamilyMismatch));
        let mut rows = pair(100, 1);
        rows.extend(pair(86_500, 2));
        assert_eq!(
            analyze(rows, 86_600, 0, 100),
            Err(Error::MultipleTradingDays)
        );
    }

    #[test]
    fn evening_rollover_keeps_both_dates_but_never_spans_sessions() {
        let mut rows = pair(100, 1);
        rows.extend(pair(400, 2));
        rows.extend(pair(700, 3));
        for r in &mut rows[..2] {
            r.session = 7474;
            r.session_date = Some("2026-01-09".into());
        }
        for r in &mut rows[2..] {
            r.session = 7475;
            r.session_date = Some("2026-01-12".into());
        }
        let report = analyze(rows, 710, 0, 100).unwrap();
        assert_eq!(report.points[0].session_date, "2026-01-09");
        assert_eq!(report.points[1].session_date, "2026-01-12");
        assert!(report.points[1].gap_before);
        assert_eq!(report.points[1].physical.delta, None);
        assert_eq!(report.points[2].physical.delta, Some(1));
        assert!(!report.stale);
    }

    #[test]
    fn missing_date_and_zero_denominator_remain_missing() {
        let mut rows = pair(100, 0);
        rows.extend(pair(200, 0));
        rows[0].session_date = None;
        let report = analyze(rows, 205, 0, 100).unwrap();
        assert_eq!(report.missing, 1);
        assert!(report.points[0].gap_before);
        assert_eq!(report.points[0].physical.imbalance, None);
        assert_eq!(report.points[0].physical.delta, None);
    }

    #[test]
    fn missing_latest_never_falls_back_and_gaps_break_delta() {
        let mut rows = pair(100, 1);
        rows.push(row(200, true, 2));
        rows.extend(pair(300, 3));
        rows.extend(pair(700, 4));
        rows.push(row(800, true, 5));
        let report = analyze(rows, 805, 0, 100).unwrap();
        assert_eq!(report.missing, 2);
        assert!(report.stale);
        assert_eq!(report.points.len(), 3);
        assert!(report.points[1].gap_before);
        assert!(report.points[2].gap_before);
        assert_eq!(report.points[1].physical.delta, None);
        assert_eq!(report.points[2].physical.delta, None);
    }

    #[test]
    fn delay_excludes_future_and_age_marks_history_stale() {
        let mut rows = pair(100, 1);
        rows.extend(pair(200, 2));
        let report = analyze(rows, 205, 10, 50).unwrap();
        assert_eq!(report.points.len(), 1);
        assert_eq!(report.points[0].available_at, 111);
        assert_eq!(report.missing, 0);
        assert!(report.stale);
        assert_eq!(
            analyze(pair(100, 1), 200, -1, 100),
            Err(Error::InvalidPolicy)
        );
        let mut bad = pair(100, 1);
        bad[0].received_at = 99;
        assert_eq!(analyze(bad, 200, 0, 100), Err(Error::InvalidClock));
    }

    #[test]
    fn duplicates_are_deterministic_and_conflicts_are_missing() {
        let mut rows = pair(100, 1);
        rows.push(rows[0].clone());
        assert_eq!(analyze(rows.clone(), 200, 0, 100).unwrap().points.len(), 1);
        rows[2].net = 2;
        rows[2].long_contracts = 2;
        let report = analyze(rows, 200, 0, 100).unwrap();
        assert_eq!(report.missing, 1);
        assert!(report.points.is_empty());
        assert!(report.stale);
    }

    #[test]
    fn checked_conversions_and_bounds() {
        let mut rows = pair(100, 0);
        rows[0].net = i64::MIN;
        rows[0].signed_short = i64::MIN;
        assert_eq!(analyze(rows, 200, 0, 100), Err(Error::Overflow));
        assert_eq!(
            analyze(vec![row(100, true, 1); 1001], 200, 0, 100),
            Err(Error::TooManyRows)
        );
    }
}
