//! Bounded FUTOI acquisition. The caller owns transport, credentials and decoding.
//!
//! `from`/`till` are inclusive MOEX calendar dates; `Latest` must be encoded
//! as `latest=1`, not as a historical range or an undocumented offset.
//! Dates returned by the endpoint are evidence, not proof of trading sessions.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Days, NaiveDate, Utc};
use terminal_domain::{
    identity::TradingDate,
    positioning::{Cohort, Family, Position, PositionRow},
};

use crate::futoi::Page;
pub use crate::futoi::PAGE_LIMIT;

pub const MAX_RANGE_DAYS: i64 = 366;
pub const MAX_REQUESTS: usize = 64;
pub const MAX_RETAINED_ROWS: usize = 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DateRange {
    pub from: NaiveDate,
    pub till: NaiveDate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Query {
    History(DateRange),
    Latest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputError {
    DateOrder,
    RangeLimit,
    RequestBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapReason {
    FetchFailed,
    BudgetExhausted,
    RowLimit,
    SaturatedDay,
    EmptyPage,
    MissingDates,
    InvalidDates,
    OutsideDates,
    WrongFamily,
    OutsideRequest,
    ConflictingRow,
    LatestIsNotHistory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub query: Query,
    pub reason: GapReason,
}

/// Endpoint-reported bounds, retained verbatim, including invalid bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub query: Query,
    pub dates: Option<(NaiveDate, NaiveDate)>,
    pub rows: usize,
}

#[derive(Debug)]
pub struct ResultSet {
    pub rows: Vec<PositionRow>,
    pub gaps: Vec<Gap>,
    pub evidence: Vec<Evidence>,
    pub requests: usize,
}

type SnapshotKey = (Cohort, i64, i64, i64, i64, Option<TradingDate>);

struct Collector {
    result: ResultSet,
    // seqnum is not a global ID: include session, cohort and snapshot times.
    snapshots: HashSet<SnapshotKey>,
    // The selected family is checked before insertion; receipt is metadata.
    rows_by_content: HashMap<(SnapshotKey, Position), usize>,
}

impl Collector {
    fn new() -> Self {
        Self {
            result: ResultSet {
                rows: Vec::new(),
                gaps: Vec::new(),
                evidence: Vec::new(),
                requests: 0,
            },
            snapshots: HashSet::new(),
            rows_by_content: HashMap::new(),
        }
    }

    fn gap(&mut self, query: Query, reason: GapReason) {
        // A bad page may contain many bad rows; record each reason only once
        // per page rather than allowing diagnostic memory to grow per row.
        let gap = Gap { query, reason };
        if !self.result.gaps.contains(&gap) {
            self.result.gaps.push(gap);
        }
    }

    fn add_row(&mut self, query: Query, row: PositionRow) {
        let content = (
            (
                row.cohort,
                row.session,
                row.sequence,
                row.traded_at,
                row.published_at,
                row.session_date.clone(),
            ),
            row.position.clone(),
        );
        if let Some(&index) = self.rows_by_content.get(&content) {
            let old = &mut self.result.rows[index];
            if (row.available_at, row.received_at) < (old.available_at, old.received_at) {
                old.received_at = row.received_at;
                old.available_at = row.available_at;
            }
            return;
        }
        if self.snapshots.contains(&content.0) {
            self.gap(query, GapReason::ConflictingRow);
        }
        if self.result.rows.len() == MAX_RETAINED_ROWS {
            self.gap(query, GapReason::RowLimit);
            return;
        }
        let index = self.result.rows.len();
        self.result.rows.push(row);
        self.snapshots.insert(content.0.clone());
        self.rows_by_content.insert(content, index);
    }

    fn page(&mut self, family: &Family, query: Query, page: Page) -> bool {
        let count = page.rows.len();
        self.result.evidence.push(Evidence {
            query,
            dates: page.dates,
            rows: count,
        });
        if count > PAGE_LIMIT {
            self.gap(query, GapReason::RowLimit);
        }
        if let Query::History(range) = query {
            if count == 0 {
                self.gap(query, GapReason::EmptyPage);
            }
            match page.dates {
                None => self.gap(query, GapReason::MissingDates),
                Some((first, last)) if first > last => self.gap(query, GapReason::InvalidDates),
                Some((first, last)) => {
                    if first > range.from {
                        let end = first.pred_opt().unwrap_or(range.till).min(range.till);
                        self.gap(
                            Query::History(DateRange {
                                from: range.from,
                                till: end,
                            }),
                            GapReason::OutsideDates,
                        );
                    }
                    if last < range.till {
                        let start = last.succ_opt().unwrap_or(range.from).max(range.from);
                        self.gap(
                            Query::History(DateRange {
                                from: start,
                                till: range.till,
                            }),
                            GapReason::OutsideDates,
                        );
                    }
                }
            }
        }
        for row in page.rows.into_iter().take(PAGE_LIMIT) {
            if row.family != *family {
                self.gap(query, GapReason::WrongFamily);
                continue;
            }
            // FUTOI tradedate is Moscow local date, distinct from session_date.
            let date = row
                .traded_at
                .checked_add(3 * 3_600)
                .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
                .map(|dt| dt.date_naive());
            if let Query::History(range) = query {
                if !date.is_some_and(|date| range.from <= date && date <= range.till) {
                    self.gap(query, GapReason::OutsideRequest);
                    continue;
                }
            }
            if let Some((first, last)) = page.dates {
                if first <= last && !date.is_some_and(|date| first <= date && date <= last) {
                    self.gap(query, GapReason::OutsideDates);
                }
            }
            self.add_row(query, row);
        }
        count >= PAGE_LIMIT
    }
}

/// Read history for one explicitly selected family with a finite request budget.
///
/// The fetch closure must issue a parameterized FUTOI request for this family
/// and query, decode at most a bounded response, and set real observation-aware
/// `available_at` (including the selected entitlement delay). Fetch errors are
/// represented as gaps; retain transport diagnostics in the caller if needed.
/// A successful result does not assert session or calendar completeness.
pub fn history<E>(
    family: &Family,
    from: NaiveDate,
    till: NaiveDate,
    budget: usize,
    mut fetch: impl FnMut(&Family, Query) -> Result<Page, E>,
) -> Result<ResultSet, InputError> {
    if from > till {
        return Err(InputError::DateOrder);
    }
    if till.signed_duration_since(from).num_days() >= MAX_RANGE_DAYS {
        return Err(InputError::RangeLimit);
    }
    if !(1..=MAX_REQUESTS).contains(&budget) {
        return Err(InputError::RequestBudget);
    }
    let mut collector = Collector::new();
    let mut pending = vec![DateRange { from, till }];
    let mut visited = HashSet::with_capacity(budget);
    while let Some(range) = pending.pop() {
        // Two saturated subranges can both split down to their shared boundary day.
        if !visited.insert(range) {
            continue;
        }
        let query = Query::History(range);
        if collector.result.rows.len() == MAX_RETAINED_ROWS {
            collector.gap(query, GapReason::RowLimit);
            continue;
        }
        if collector.result.requests == budget {
            collector.gap(query, GapReason::BudgetExhausted);
            continue;
        }
        collector.result.requests += 1;
        match fetch(family, query) {
            Err(_) => collector.gap(query, GapReason::FetchFailed),
            Ok(page) => {
                if collector.page(family, query, page) {
                    let days = range.till.signed_duration_since(range.from).num_days();
                    if days == 0 {
                        collector.gap(query, GapReason::SaturatedDay);
                    } else {
                        let middle = range
                            .from
                            .checked_add_days(Days::new((days / 2) as u64))
                            .expect("within range");
                        // Adjacent two-day ranges cannot overlap and both shrink.
                        let right_from = if days == 1 { range.till } else { middle };
                        pending.push(DateRange {
                            from: right_from,
                            till: range.till,
                        });
                        pending.push(DateRange {
                            from: range.from,
                            till: middle,
                        });
                    }
                }
            }
        }
    }
    Ok(collector.result)
}

/// Fetch `latest=1` once. It is always marked as not covering history.
pub fn latest<E>(
    family: &Family,
    mut fetch: impl FnMut(&Family, Query) -> Result<Page, E>,
) -> ResultSet {
    let mut collector = Collector::new();
    let query = Query::Latest;
    collector.gap(query, GapReason::LatestIsNotHistory);
    collector.result.requests = 1;
    match fetch(family, query) {
        Ok(page) => {
            if collector.page(family, query, page) {
                collector.gap(query, GapReason::RowLimit);
            }
        }
        Err(_) => collector.gap(query, GapReason::FetchFailed),
    }
    collector.result
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_domain::{identity::TradingDate, positioning::Position};

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2025, 1, n).unwrap()
    }

    fn family() -> Family {
        Family::new("RI").unwrap()
    }

    fn row(day: u32, sequence: i64, received: i64) -> PositionRow {
        PositionRow {
            family: family(),
            cohort: Cohort::PhysicalPerson,
            session: 7,
            sequence,
            traded_at: self::day(day)
                .and_hms_opt(9, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp(),
            published_at: 10,
            session_date: Some(TradingDate::new("2025-01-02").unwrap()),
            received_at: received,
            available_at: received,
            position: Position::new(1, 2, -1, 1, 1).unwrap(),
        }
    }

    fn page(rows: Vec<PositionRow>, from: u32, till: u32) -> Page {
        Page {
            rows,
            dates: Some((day(from), day(till))),
        }
    }

    fn has(result: &ResultSet, query: Query, reason: GapReason) -> bool {
        result.gaps.contains(&Gap { query, reason })
    }

    #[test]
    fn split_overlaps_and_deduplicates_with_earliest_observation() {
        let mut queries = Vec::new();
        let result = history(&family(), day(1), day(3), 5, |_, query| {
            queries.push(query);
            let range = match query {
                Query::History(r) => r,
                _ => unreachable!(),
            };
            if range.from == day(1) && range.till == day(3) {
                Ok::<_, ()>(page(vec![row(2, 1, 30); PAGE_LIMIT], 1, 3))
            } else {
                Ok(page(
                    vec![row(2, 1, if range.from == day(1) { 20 } else { 40 })],
                    1,
                    3,
                ))
            }
        })
        .unwrap();
        assert_eq!(
            queries,
            vec![
                Query::History(DateRange {
                    from: day(1),
                    till: day(3)
                }),
                Query::History(DateRange {
                    from: day(1),
                    till: day(2)
                }),
                Query::History(DateRange {
                    from: day(2),
                    till: day(3)
                }),
            ]
        );
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].received_at, 20);
        assert_eq!(result.rows[0].available_at, 20);
        assert!(result.gaps.is_empty());
    }

    #[test]
    fn saturated_single_day_and_budget_are_explicit() {
        let single = history(&family(), day(1), day(1), 10, |_, _| {
            Ok::<_, ()>(page(vec![row(1, 1, 20); PAGE_LIMIT], 1, 1))
        })
        .unwrap();
        assert_eq!(single.requests, 1);
        assert!(has(
            &single,
            Query::History(DateRange {
                from: day(1),
                till: day(1)
            }),
            GapReason::SaturatedDay
        ));
        let partial = history(&family(), day(1), day(3), 1, |_, _| {
            Ok::<_, ()>(page(vec![row(2, 1, 20); PAGE_LIMIT], 1, 3))
        })
        .unwrap();
        assert_eq!(partial.requests, 1);
        assert_eq!(
            partial
                .gaps
                .iter()
                .filter(|g| g.reason == GapReason::BudgetExhausted)
                .count(),
            2
        );
    }

    #[test]
    fn validates_inputs_and_preserves_partial_evidence() {
        assert!(matches!(
            history(&family(), day(3), day(1), 1, |_, _| Err::<Page, _>(())),
            Err(InputError::DateOrder)
        ));
        assert!(matches!(
            history(&family(), day(1), day(2), 0, |_, _| Err::<Page, _>(())),
            Err(InputError::RequestBudget)
        ));
        assert!(matches!(
            history(
                &family(),
                day(1),
                day(1).checked_add_days(Days::new(366)).unwrap(),
                1,
                |_, _| Err::<Page, _>(())
            ),
            Err(InputError::RangeLimit)
        ));
        let r = history(&family(), day(1), day(3), 1, |_, _| {
            Ok::<_, ()>(page(vec![row(2, 1, 20)], 2, 2))
        })
        .unwrap();
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.evidence[0].dates, Some((day(2), day(2))));
        assert!(has(
            &r,
            Query::History(DateRange {
                from: day(1),
                till: day(1)
            }),
            GapReason::OutsideDates
        ));
        assert!(has(
            &r,
            Query::History(DateRange {
                from: day(3),
                till: day(3)
            }),
            GapReason::OutsideDates
        ));
    }

    #[test]
    fn wrong_family_conflicts_and_missing_dates_are_visible() {
        let result = history(&family(), day(1), day(1), 1, |_, _| {
            let mut wrong = row(1, 1, 30);
            wrong.family = Family::new("SI").unwrap();
            let mut conflict = row(1, 2, 30);
            conflict.position = Position::new(2, 3, -1, 1, 1).unwrap();
            Ok::<_, ()>(Page {
                rows: vec![wrong, row(1, 2, 20), conflict],
                dates: None,
            })
        })
        .unwrap();
        let q = Query::History(DateRange {
            from: day(1),
            till: day(1),
        });
        assert_eq!(result.rows.len(), 2);
        for reason in [
            GapReason::WrongFamily,
            GapReason::ConflictingRow,
            GapReason::MissingDates,
        ] {
            assert!(has(&result, q, reason));
        }
    }

    #[test]
    fn many_conflicts_and_reverse_order_repeats_keep_first_order_and_earliest_time() {
        let query = Query::History(DateRange {
            from: day(1),
            till: day(1),
        });
        let mut collector = Collector::new();
        for value in 0..750 {
            let mut item = row(1, 1, 100);
            item.position = Position::new(value, value + 1, -1, 1, 1).unwrap();
            collector.add_row(query, item);
        }
        for value in (0..750).rev() {
            let mut item = row(1, 1, 50);
            item.position = Position::new(value, value + 1, -1, 1, 1).unwrap();
            collector.add_row(query, item);
        }
        assert_eq!(collector.result.rows.len(), 750);
        assert_eq!(
            collector.result.gaps,
            vec![Gap {
                query,
                reason: GapReason::ConflictingRow,
            }]
        );
        for (value, item) in collector.result.rows.iter().enumerate() {
            assert_eq!(
                item.position,
                Position::new(value as i64, value as i64 + 1, -1, 1, 1).unwrap()
            );
            assert_eq!((item.available_at, item.received_at), (50, 50));
        }
    }

    #[test]
    fn optional_session_date_is_part_of_snapshot_identity() {
        let query = Query::History(DateRange {
            from: day(1),
            till: day(1),
        });
        let mut collector = Collector::new();
        let mut unknown = row(1, 1, 100);
        unknown.session_date = None;
        collector.add_row(query, unknown.clone());
        unknown.received_at = 50;
        unknown.available_at = 50;
        collector.add_row(query, unknown.clone());
        collector.add_row(query, row(1, 1, 75));
        assert_eq!(collector.result.rows.len(), 2);
        assert!(collector.result.gaps.is_empty());
        assert_eq!(collector.result.rows[0].available_at, 50);
        assert!(collector.result.rows[0].session_date.is_none());
        assert!(collector.result.rows[1].session_date.is_some());

        unknown.position = Position::new(2, 3, -1, 1, 1).unwrap();
        collector.add_row(query, unknown);
        assert_eq!(collector.result.rows.len(), 3);
        assert!(has(&collector.result, query, GapReason::ConflictingRow));
    }

    #[test]
    fn empty_history_page_is_a_gap_even_with_dates_but_latest_is_not_history() {
        let result = history(&family(), day(1), day(1), 1, |_, _| {
            Ok::<_, ()>(page(Vec::new(), 1, 1))
        })
        .unwrap();
        assert!(has(
            &result,
            Query::History(DateRange {
                from: day(1),
                till: day(1),
            }),
            GapReason::EmptyPage
        ));
        let result = latest(&family(), |_, _| Ok::<_, ()>(page(Vec::new(), 1, 1)));
        assert!(has(&result, Query::Latest, GapReason::LatestIsNotHistory));
        assert!(!has(&result, Query::Latest, GapReason::EmptyPage));
    }

    #[test]
    fn out_of_range_rows_and_fetch_failures_do_not_hide_partial_data() {
        let result = history(&family(), day(1), day(3), 3, |_, query| {
            let range = match query {
                Query::History(range) => range,
                _ => unreachable!(),
            };
            if range.from == day(1) && range.till == day(3) {
                let mut rows = vec![row(2, 1, 20); PAGE_LIMIT - 1];
                rows.push(row(4, 2, 20));
                Ok::<_, ()>(page(rows, 1, 3))
            } else if range.from == day(1) {
                Err(())
            } else {
                Ok(page(vec![row(2, 1, 25)], 1, 3))
            }
        })
        .unwrap();
        assert_eq!(result.rows.len(), 1);
        assert!(has(
            &result,
            Query::History(DateRange {
                from: day(1),
                till: day(3)
            }),
            GapReason::OutsideRequest
        ));
        assert!(has(
            &result,
            Query::History(DateRange {
                from: day(1),
                till: day(2)
            }),
            GapReason::FetchFailed
        ));
        assert_eq!(result.evidence.len(), 2);
    }

    #[test]
    fn latest_never_claims_history_and_row_memory_is_bounded() {
        let result = latest(&family(), |_, q| {
            assert_eq!(q, Query::Latest);
            Ok::<_, ()>(page(
                (0..PAGE_LIMIT + 1).map(|i| row(1, i as i64, 20)).collect(),
                1,
                1,
            ))
        });
        assert_eq!(result.rows.len(), PAGE_LIMIT);
        assert!(has(&result, Query::Latest, GapReason::LatestIsNotHistory));
        assert!(has(&result, Query::Latest, GapReason::RowLimit));
        let mut fetched = HashSet::new();
        let result = history(&family(), day(1), day(31), MAX_REQUESTS, |_, q| {
            let range = match q {
                Query::History(r) => r,
                _ => unreachable!(),
            };
            assert!(fetched.insert(range), "duplicate request: {range:?}");
            let d = range.from.signed_duration_since(day(1)).num_days() as u32 + 1;
            Ok::<_, ()>(page(
                (0..PAGE_LIMIT)
                    .map(|i| row(d, i as i64 + i64::from(d) * PAGE_LIMIT as i64, 20))
                    .collect(),
                1,
                31,
            ))
        })
        .unwrap();
        assert_eq!(result.rows.len(), MAX_RETAINED_ROWS);
        assert_eq!(result.requests, fetched.len());
        assert!(result.requests <= MAX_REQUESTS);
        assert!(result.gaps.iter().any(|g| g.reason == GapReason::RowLimit));
    }
}
