use terminal_analytics::macro_context::{Change, Interval, SeriesKey};
use terminal_analytics::positioning::Gap;
use terminal_domain::identity::TradingDate;
use terminal_domain::positioning::{Cohort, Family, Position, PositionRow};
use terminal_research::evaluation::{forecast, walk_forward, Fold, Forecast, Plan, Status};
use terminal_research::hypotheses::positioning::{dataset, PriceInterval};
use terminal_research::hypotheses::{Definition, PositioningRule};
use terminal_research::{Direction, Scope};

fn scope() -> Scope {
    Scope {
        target: SeriesKey {
            instrument: "SI-DEC".into(),
            series: "close".into(),
            lineage: "fixture-v1".into(),
        },
        timeframe: "10s".into(),
        calendar_revision: "test-calendar".into(),
        regime: "fixture".into(),
        definition: Definition::Positioning(PositioningRule {
            family: Family::new("Si").unwrap(),
            cohort: Cohort::PhysicalPerson,
            lookback_seconds: 10,
            max_age_seconds: 20,
            target_span: 10,
            target_change: Change::Absolute,
            threshold: 0.0,
            inverse: false,
        }),
    }
}

fn fixture() -> (Vec<PositionRow>, Vec<PriceInterval>) {
    let mut rows = Vec::new();
    let mut prices = Vec::new();
    let mut price = 1000;
    for i in 0..101 {
        let traded = 9 + i * 10;
        // Alternating stock changes, not transactions or person counts.
        let net = if i % 2 == 0 { 10 } else { 12 };
        for cohort in [Cohort::PhysicalPerson, Cohort::LegalEntity] {
            rows.push(PositionRow {
                family: Family::new("Si").unwrap(),
                cohort,
                session: 1,
                sequence: i,
                traded_at: traded,
                published_at: traded,
                session_date: Some(TradingDate::new("2026-12-15").unwrap()),
                received_at: traded + 1,
                available_at: traded,
                position: Position::new(
                    if cohort == Cohort::PhysicalPerson {
                        net
                    } else {
                        5
                    },
                    if cohort == Cohort::PhysicalPerson {
                        net
                    } else {
                        5
                    },
                    0,
                    1,
                    0,
                )
                .unwrap(),
            });
        }
        if i > 0 {
            let start = traded + 1;
            let next = price + if i % 2 == 0 { -1 } else { 1 };
            prices.push(PriceInterval {
                interval: Interval {
                    start,
                    end: start + 10,
                    available_at: start + 10,
                    from: price,
                    to: next,
                },
                start_available_at: start,
            });
            price = next;
        }
    }
    (rows, prices)
}

#[test]
fn research_path_uses_one_cohort_and_subsequent_prices() {
    let (rows, prices) = fixture();
    let scope = scope();
    let data = dataset(
        scope.clone(),
        "fixture-1".into(),
        &scope.target,
        &prices,
        &rows,
        &[],
        2000,
    )
    .unwrap();
    assert_eq!(data.examples.len(), 100);
    let first = data.examples[0];
    assert_eq!(
        (
            first.feature.event_at,
            first.feature.available_at,
            first.feature.decision_at
        ),
        (19, 20, 20)
    );
    assert_eq!(
        (
            first.feature.value,
            first.feature.signal,
            first.target_at,
            first.outcome
        ),
        (2.0, Direction::Up, 30, Direction::Up)
    );
    let fold = [Fold {
        train_from: 20,
        calibrate_from: 420,
        test_from: 720,
        test_until: 1020,
    }];
    let report = walk_forward(
        &data,
        Plan {
            folds: &fold,
            gap: 0,
            as_of: 1020,
            min_train: 10,
            min_calibration: 10,
            min_test: 10,
            min_test_per_direction: 3,
            min_brier_gain: 0.01,
            min_effect: 0.1,
        },
    )
    .unwrap();
    assert_ne!(report.status, Status::Insufficient);
    assert!(report.folds[0].candidate.is_some());

    let mut legal_scope = scope.clone();
    let Definition::Positioning(rule) = &mut legal_scope.definition else {
        unreachable!()
    };
    rule.cohort = Cohort::LegalEntity;
    let legal = dataset(
        legal_scope,
        "fixture-1".into(),
        &scope.target,
        &prices,
        &rows,
        &[],
        2000,
    )
    .unwrap();
    assert!(legal.examples.iter().all(|e| e.feature.value == 0.0));
    assert_ne!(data.scope, legal.scope);
    assert!(matches!(
        forecast(report.model.as_ref(), &legal.scope, Some(first.feature)),
        Forecast::OutOfDomain(_)
    ));
    for changed in [
        {
            let mut s = scope.clone();
            let Definition::Positioning(rule) = &mut s.definition else {
                unreachable!()
            };
            rule.family = Family::new("RI").unwrap();
            s
        },
        {
            let mut s = scope.clone();
            let Definition::Positioning(rule) = &mut s.definition else {
                unreachable!()
            };
            rule.lookback_seconds += 1;
            s
        },
        {
            let mut s = scope.clone();
            let Definition::Positioning(rule) = &mut s.definition else {
                unreachable!()
            };
            rule.max_age_seconds += 1;
            s
        },
        {
            let mut s = scope.clone();
            let Definition::Positioning(rule) = &mut s.definition else {
                unreachable!()
            };
            rule.target_span += 1;
            s
        },
    ] {
        assert!(matches!(
            forecast(report.model.as_ref(), &changed, Some(first.feature)),
            Forecast::OutOfDomain(_)
        ));
    }
}

#[test]
fn as_known_receipts_gaps_conflicts_and_price_coverage_exclude_hindsight() {
    let (mut rows, mut prices) = fixture();
    let scope = scope();
    // Both rows are backdated but unavailable until after the first decision.
    for row in rows.iter_mut().filter(|r| r.traded_at == 19) {
        row.received_at = 21;
    }
    // A known interval gap blocks the window at 50, never the prior decision.
    let gaps = [Gap::new(Family::new("Si").unwrap(), 45, 45, 50).unwrap()];
    // Delayed price baseline and missing price interval cannot become labels.
    prices[4].start_available_at += 1;
    prices.remove(6);
    let mut conflict = rows
        .iter()
        .find(|r| r.traded_at == 89 && r.cohort == Cohort::PhysicalPerson)
        .unwrap()
        .clone();
    conflict.position = Position::new(20, 20, 0, 1, 0).unwrap();
    rows.push(conflict);
    let data = dataset(
        scope.clone(),
        "fixture-2".into(),
        &scope.target,
        &prices,
        &rows,
        &gaps,
        2000,
    )
    .unwrap();
    let decisions: Vec<_> = data
        .examples
        .iter()
        .map(|e| e.feature.decision_at)
        .collect();
    for excluded in [20, 50, 60, 80, 90] {
        assert!(
            !decisions.contains(&excluded),
            "unexpected decision {excluded}"
        );
    }
    assert!(decisions.contains(&40));
    assert!(data
        .examples
        .iter()
        .all(|e| e.feature.available_at <= e.feature.decision_at
            && e.target_at > e.feature.decision_at));
    let earlier = dataset(
        scope.clone(),
        "fixture-2".into(),
        &scope.target,
        &prices,
        &rows,
        &gaps,
        39,
    )
    .unwrap();
    assert!(earlier.examples.iter().all(|e| e.target_available_at <= 39));

    let mut duplicate = prices.clone();
    duplicate.insert(1, duplicate[0]);
    assert!(dataset(
        scope.clone(),
        "fixture-2".into(),
        &scope.target,
        &duplicate,
        &rows,
        &gaps,
        2000
    )
    .is_err());
    let mut wrong = scope.target.clone();
    wrong.lineage = "other".into();
    assert!(dataset(
        scope,
        "fixture-2".into(),
        &wrong,
        &prices,
        &rows,
        &gaps,
        2000
    )
    .is_err());
}

#[test]
fn later_correction_and_label_receipt_cannot_change_earlier_evidence() {
    let (mut rows, mut prices) = fixture();
    let scope = scope();
    let base = dataset(
        scope.clone(),
        "before".into(),
        &scope.target,
        &prices,
        &rows,
        &[],
        2000,
    )
    .unwrap();
    let mut revision = rows
        .iter()
        .find(|r| r.traded_at == 19 && r.cohort == Cohort::PhysicalPerson)
        .unwrap()
        .clone();
    revision.received_at = 100;
    revision.position = Position::new(30, 30, 0, 1, 0).unwrap();
    rows.push(revision);
    prices[0].interval.available_at = 40;
    let early = dataset(
        scope.clone(),
        "after".into(),
        &scope.target,
        &prices,
        &rows,
        &[],
        39,
    )
    .unwrap();
    assert!(early.examples.iter().all(|e| e.feature.decision_at != 20));
    let later = dataset(
        scope.clone(),
        "after".into(),
        &scope.target,
        &prices,
        &rows,
        &[],
        2000,
    )
    .unwrap();
    let first = later
        .examples
        .iter()
        .find(|e| e.feature.decision_at == 20)
        .unwrap();
    assert_eq!(first.feature.value, base.examples[0].feature.value);
    assert_eq!(first.feature.available_at, 20);
    assert_eq!(first.target_available_at, 40);
}
