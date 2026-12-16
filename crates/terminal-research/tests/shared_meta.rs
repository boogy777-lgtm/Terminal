//! AT-22 / REG-01, round 8. Synthetic minute intervals, Windows 11 / Rust 1.100.1.
//! Run: `cargo test --offline --locked -j 2 -p terminal-research --test shared_meta`.

use terminal_analytics::macro_context::{
    correlation, Association, Change, Interval, Join, Series, SeriesKey,
};
use terminal_research::evaluation::{forecast, walk_forward, Fold, Forecast, Plan, Status};
use terminal_research::hypotheses::{macro_dataset, Definition, MacroRule};
use terminal_research::{Error, Scope};

const SNAPSHOT: i64 = 201;
const GAP: i64 = 102;
const LATE: i64 = 111;
const PLAN: Plan<'_> = Plan {
    folds: &[Fold {
        train_from: 0,
        calibrate_from: 60,
        test_from: 90,
        test_until: 120,
    }],
    gap: 2,
    as_of: 120,
    min_train: 25,
    min_calibration: 15,
    min_test: 15,
    min_test_per_direction: 5,
    min_brier_gain: 0.02,
    min_effect: 0.4,
};

fn key(instrument: &str, lineage: &str) -> SeriesKey {
    SeriesKey {
        instrument: instrument.into(),
        series: format!("{instrument}/m1"),
        lineage: lineage.into(),
    }
}

fn series<'a>(key: &'a SeriesKey, intervals: &'a [Interval]) -> Series<'a> {
    Series {
        key,
        intervals,
        change: Change::Absolute,
    }
}

fn prices(mut level: i64, tick_move: impl Fn(i64) -> i64) -> Vec<Interval> {
    (0..SNAPSHOT)
        .map(|start| {
            let from = level;
            level += tick_move(start);
            Interval {
                start,
                end: start + 1,
                available_at: start + 1,
                from,
                to: level,
            }
        })
        .collect()
}

fn dollar_move(at: i64) -> i64 {
    [7, -5, 3, -9, 0, 11, -4][at.rem_euclid(7) as usize]
}

#[test]
fn macro_lag_and_cutoff_match_independent_goldens() {
    let factor_key = key("FACTOR", "fixture/factor");
    let target_key = key("TARGET", "fixture/target");
    let intervals = |levels: &[i64]| {
        levels
            .windows(2)
            .enumerate()
            .map(|(i, pair)| Interval {
                start: i as i64 * 10,
                end: (i as i64 + 1) * 10,
                available_at: (i as i64 + 1) * 10,
                from: pair[0],
                to: pair[1],
            })
            .collect::<Vec<_>>()
    };
    let mut factor_rows = intervals(&[-3, 0, -5, -3, 4, 4, 5, 3, 8]);
    factor_rows[2].available_at = 41;
    factor_rows[3].available_at = 50;
    let mut target_rows = intervals(&[-1, -4, 2, -3, 1, 0, -6, -6, -4]);
    target_rows[7].available_at = 85;
    let factor = series(&factor_key, &factor_rows);
    let build = |rows: &[Interval], lag, cutoff| {
        let target = series(&target_key, rows);
        let scope = Scope {
            target: target_key.clone(),
            timeframe: "10s".into(),
            calendar_revision: "fixture/ten-seconds/v1".into(),
            regime: "fixture".into(),
            definition: Definition::MacroLeadLag(MacroRule {
                factor: factor_key.clone(),
                factor_change: Change::Absolute,
                target_change: Change::Absolute,
                lag,
                max_age: 10,
                target_span: 10,
                threshold: 0.0,
                inverse: false,
            }),
        };
        macro_dataset(scope, "lag-cutoff".into(), target, factor, cutoff).unwrap()
    };
    let measure = |rows: &[Interval], lag, cutoff| {
        correlation(
            series(&target_key, rows),
            Some(factor),
            Join {
                expected_factor: &factor_key,
                lag,
                max_age: 10,
                as_of: cutoff,
            },
        )
        .unwrap()
    };

    // Fixed Pearson values are independently calculated from the selected changes.
    for (lag, cutoff, count, expected) in [
        (1, 80, 4, 0.7434568349820312),
        (2, 80, 4, -0.9681520675584877), // -273 / sqrt(79513)
        (2, 85, 5, -0.9031537397539684),
    ] {
        let dataset = build(&target_rows, lag, cutoff);
        assert_eq!(dataset.examples.len(), count);
        match measure(&target_rows, lag, cutoff) {
            Association::Measured {
                pairs,
                correlation: Some(actual),
            } => {
                assert_eq!(pairs, count);
                assert!(
                    (actual - expected).abs() < 1e-14,
                    "lag={lag} cutoff={cutoff}: expected {expected}, got {actual}"
                );
            }
            actual => panic!("expected measured correlation, got {actual:?}"),
        }
    }

    let early = build(&target_rows, 2, 80);
    let features: Vec<_> = early
        .examples
        .iter()
        .map(|e| (e.feature.decision_at, e.feature.value))
        .collect();
    assert_eq!(features, [(20, 3.0), (30, -5.0), (50, 7.0), (60, 0.0)]);
    let at_decision = &early.examples[2];
    assert_eq!(
        (
            at_decision.feature.available_at,
            at_decision.feature.decision_at
        ),
        (50, 50)
    );
    assert_eq!(build(&target_rows, 2, 84).examples.len(), 4);
    assert_eq!(measure(&target_rows, 2, 80), measure(&target_rows, 2, 84));
    let at_cutoff = build(&target_rows, 2, 85);
    let last = at_cutoff.examples.last().unwrap();
    assert_eq!(
        (last.feature.decision_at, last.target_available_at),
        (70, 85)
    );

    let mut revised = target_rows.clone();
    revised[7].to = 1_000;
    let snapshot = |rows: &[Interval]| {
        build(rows, 2, 80)
            .examples
            .iter()
            .map(|e| {
                (
                    e.feature.event_at,
                    e.feature.available_at,
                    e.feature.decision_at,
                    e.feature.signal,
                    e.feature.value,
                    e.target_at,
                    e.target_available_at,
                    e.outcome,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(snapshot(&target_rows), snapshot(&revised));
    assert_eq!(measure(&target_rows, 2, 80), measure(&revised, 2, 80));
    assert_ne!(measure(&target_rows, 2, 85), measure(&revised, 2, 85));
}

#[test]
fn two_instruments_share_meta_and_revalidate_an_explicit_proxy() {
    let dxy_key = key("ICE:DXY", "fixture/ice-dxy/route-1");
    let proxy_key = key("FIXTURE:USD-BASKET", "fixture/route-2/proxy-for-ICE:DXY");
    let mut dxy_rows = prices(104_000, dollar_move);
    dxy_rows[LATE as usize - 1].available_at += 1;
    dxy_rows.retain(|row| row.end != GAP);
    let proxy_rows = prices(97_000, |t| {
        // The basket tracks DXY during initial fitting, then diverges out of sample.
        let weight = if t < 90 { 2 } else { -2 };
        weight * dollar_move(t) + t % 3 - 1
    });
    // Both targets borrow the same interval allocation and key per META binding.
    let dxy = series(&dxy_key, &dxy_rows);
    let proxy = series(&proxy_key, &proxy_rows);
    for (instrument, opening, beta) in [("COMEX:GCZ6", 264_000, -3), ("FX:USDJPY", 149_000, 2)] {
        let target_rows = prices(opening, |t| beta * dollar_move(t - 1) + t % 5 - 2);
        let target_key = key(instrument, "fixture/target-quotes/route-1");
        let target = series(&target_key, &target_rows);
        let build = |expected: &SeriesKey, factor, revision: &str| {
            let scope = Scope {
                target: target_key.clone(),
                timeframe: "m1".into(),
                calendar_revision: "fixture/synchronized-minutes/v1".into(),
                regime: "fixture".into(),
                definition: Definition::MacroLeadLag(MacroRule {
                    factor: expected.clone(),
                    factor_change: dxy.change,
                    target_change: target.change,
                    lag: 1,
                    max_age: 0,
                    target_span: 1,
                    threshold: 2.0,
                    inverse: beta < 0,
                }),
            };
            macro_dataset(scope, revision.into(), target, factor, SNAPSHOT)
        };
        let original = build(dxy.key, dxy, "meta-dxy-r1").unwrap();
        assert_eq!(original.examples.len(), SNAPSHOT as usize - 3);
        assert!(original
            .examples
            .iter()
            .all(|e| !matches!(e.feature.decision_at, GAP | LATE)));
        let original_report = walk_forward(&original, PLAN).unwrap();
        assert_eq!(original_report.status, Status::Supported, "{instrument}");
        let feature = original.examples.last().unwrap().feature;
        assert_eq!((feature.decision_at, feature.value), (200, -9.0));
        let old_model = original_report.model.as_ref();
        match forecast(old_model, &original.scope, Some(feature)) {
            Forecast::Ready { probabilities, .. } => {
                assert!((probabilities.down - probabilities.up) * beta as f64 > 0.0);
            }
            actual => panic!("{instrument}: expected a validated DXY forecast, got {actual:?}"),
        }

        assert!(matches!(
            build(dxy.key, proxy, "wrong-factor"),
            Err(Error::Invalid(_))
        ));
        let missing = build(dxy.key, series(dxy.key, &[]), "missing-dxy").unwrap();
        assert!(missing.examples.is_empty());
        let missing_status = walk_forward(&missing, PLAN).unwrap().status;
        assert_eq!(missing_status, Status::Insufficient, "{instrument}");
        assert!(matches!(
            forecast(old_model, &missing.scope, None),
            Forecast::Unavailable(_)
        ));

        let replaced = build(proxy.key, proxy, "meta-proxy-r2").unwrap();
        let proxy_feature = replaced.examples.last().unwrap().feature;
        assert_eq!(
            (proxy_feature.decision_at, proxy_feature.value),
            (200, 18.0)
        );
        assert!(matches!(
            forecast(old_model, &replaced.scope, Some(proxy_feature)),
            Forecast::OutOfDomain(_)
        ));
        let proxy_report = walk_forward(&replaced, PLAN).unwrap();
        assert_eq!(proxy_report.dataset_revision, "meta-proxy-r2");
        assert_eq!(proxy_report.scope, replaced.scope);
        assert_eq!(proxy_report.status, Status::Rejected, "{instrument}");
        assert!(proxy_report.model.is_none());
    }
}
