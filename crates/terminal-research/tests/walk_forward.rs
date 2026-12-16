mod support;

use support::{
    ema_rejected_fixture, ema_rejected_plan, ema_rows, ema_short_dataset, ema_short_rows, key,
    late_label_plan, macro_fixture, macro_fixture_with_target, observe, plan, MacroCase,
    EMA_SHORT_RULE, FOLDS,
};
use terminal_analytics::macro_context::Change;
use terminal_analytics::Error as AnalyticsError;
use terminal_research::evaluation::{forecast, walk_forward, Fold, Forecast, Status};
use terminal_research::hypotheses::{ema_trials, Definition, EmaRule};
use terminal_research::{Direction, Error};

#[test]
fn declared_change_checks_endpoints_denominator_and_finite_result() {
    use Change::{Absolute, Fraction, Log};

    for change in [Absolute, Fraction, Log] {
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                change.apply(invalid, 1.0),
                Err(AnalyticsError::Invalid(_))
            ));
            assert!(matches!(
                change.apply(1.0, invalid),
                Err(AnalyticsError::Invalid(_))
            ));
        }
    }

    assert_eq!(Absolute.apply(-4.0, 0.0).unwrap(), 4.0);
    assert_eq!(Fraction.apply(4.0, 0.0).unwrap(), -1.0);
    for (change, from, to) in [
        (Fraction, 0.0, 2.0),
        (Fraction, -2.0, -1.0),
        (Fraction, 2.0, -1.0),
        (Log, 0.0, 2.0),
        (Log, 2.0, 0.0),
        (Log, -2.0, 1.0),
        (Log, 2.0, -1.0),
    ] {
        assert!(matches!(
            change.apply(from, to),
            Err(AnalyticsError::Invalid(_))
        ));
    }
    assert!(matches!(
        Absolute.apply(-f64::MAX, f64::MAX),
        Err(AnalyticsError::Numerical(_))
    ));
    assert!(matches!(
        Fraction.apply(f64::MIN_POSITIVE, f64::MAX),
        Err(AnalyticsError::Numerical(_))
    ));
    let extreme_log = Log.apply(f64::MIN_POSITIVE, f64::MAX).unwrap();
    assert!(extreme_log.is_finite() && extreme_log > 0.0);
    assert!((Log.apply(4.0, 8.0).unwrap() - std::f64::consts::LN_2).abs() < 1e-14);
}

#[test]
fn signed_macro_target_is_preserved_or_explicitly_rejected_by_transform() {
    for change in [Change::Fraction, Change::Log] {
        // Negative base, zero base, or positive base with a negative endpoint.
        for base in [-10, 0, 10] {
            assert!(matches!(
                macro_fixture_with_target(MacroCase::Aligned, change, base),
                Err(Error::Analytics(AnalyticsError::Invalid(_)))
            ));
        }
    }

    let dataset = macro_fixture_with_target(MacroCase::Aligned, Change::Absolute, -10).unwrap();
    let first = &dataset.examples[0];
    assert_eq!(first.feature.decision_at, 1);
    assert_eq!(first.outcome, Direction::Up); // -10 to +10
    assert_eq!(dataset.examples[1].outcome, Direction::Down); // -10 to -30

    let report = walk_forward(&dataset, plan(&FOLDS)).unwrap();
    assert_eq!(report.status, Status::Supported);
    let feature = terminal_research::Feature {
        event_at: report.as_of,
        available_at: report.as_of,
        decision_at: report.as_of,
        ..first.feature
    };
    let probabilities = ready_probabilities(forecast(
        report.model.as_ref(),
        &dataset.scope,
        Some(feature),
    ));
    assert!(probabilities[2] > probabilities[0]);

    let mut different_target = dataset.scope.clone();
    let Definition::MacroLeadLag(rule) = &mut different_target.definition else {
        unreachable!()
    };
    rule.target_change = Change::Log;
    assert_eq!(
        forecast(report.model.as_ref(), &different_target, Some(feature)),
        Forecast::OutOfDomain("scope, hypothesis settings or lineage has changed")
    );
}

fn ready_probabilities(result: Forecast) -> [f64; 3] {
    let Forecast::Ready { probabilities, .. } = result else {
        panic!("no applicable fixture model: {result:?}");
    };
    let values = [probabilities.down, probabilities.flat, probabilities.up];
    assert!(values
        .into_iter()
        .all(|p| p.is_finite() && (0.0..=1.0).contains(&p)));
    assert!((values.into_iter().sum::<f64>() - 1.0).abs() < 1e-12);
    values
}

#[test]
fn macro_walk_forward_reports_held_out_calibration_baseline_and_no_leakage() {
    let mut dataset = macro_fixture(MacroCase::Aligned);
    assert!(!dataset.examples.iter().any(|e| e.feature.decision_at == 14));
    let result = walk_forward(&dataset, plan(&FOLDS)).unwrap();
    assert_eq!(result.status, Status::Supported);
    assert_eq!(result.definition_version, 1);
    assert_eq!(result.model.as_ref().unwrap().definition_version(), 1);
    assert_eq!(result.effect_range, Some((2.0, 2.0)));
    let first = &result.folds[0];
    assert_eq!(
        (first.train, first.calibration, first.test, first.purged),
        (54, 27, 27, 10)
    );
    let loss = first.candidate.as_ref().unwrap();
    let baseline = first.baseline.as_ref().unwrap();
    assert!(loss.brier < baseline.brier && loss.log_loss < baseline.log_loss);
    for class in &loss.reliability {
        assert_eq!(class.iter().map(|b| b.count).sum::<usize>(), first.test);
        assert!(class
            .iter()
            .all(|b| (0.0..=1.0).contains(&b.observed_frequency)));
    }
    assert_eq!(
        result.model.as_ref().unwrap().dataset_revision,
        dataset.revision
    );
    for row in dataset.examples.iter_mut().filter(|e| {
        matches!(
            e.feature.decision_at,
            5 | 57 | 58 | 59 | 87 | 88 | 89 | 117 | 118 | 119
        )
    }) {
        row.outcome = Direction::Flat;
    }
    let revised = walk_forward(&dataset, plan(&FOLDS)).unwrap();
    assert_eq!(
        revised.folds[0].candidate.as_ref().unwrap().brier,
        loss.brier
    );
    assert_eq!(
        revised.folds[0].calibration_weight,
        first.calibration_weight
    );
}

#[test]
fn out_of_scope_absent_or_future_models_never_return_percentages() {
    let dataset = macro_fixture(MacroCase::Aligned);
    let result = walk_forward(&dataset, plan(&FOLDS)).unwrap();
    let mut feature = dataset.examples[0].feature;
    assert_eq!(
        forecast(result.model.as_ref(), &dataset.scope, Some(feature)),
        Forecast::Uncalibrated("acceptance results were not yet known at decision time")
    );
    feature.decision_at = 201;
    assert!(matches!(
        forecast(result.model.as_ref(), &dataset.scope, Some(feature)),
        Forecast::Unavailable(_)
    ));
    feature.event_at = 201;
    feature.available_at = 201;
    ready_probabilities(forecast(
        result.model.as_ref(),
        &dataset.scope,
        Some(feature),
    ));
    let mut proxy = dataset.scope.clone();
    let Definition::MacroLeadLag(rule) = &mut proxy.definition else {
        unreachable!()
    };
    rule.factor = key("unapproved-proxy");
    assert_eq!(
        forecast(result.model.as_ref(), &proxy, Some(feature)),
        Forecast::OutOfDomain("scope, hypothesis settings or lineage has changed")
    );
    let mut novel = dataset.scope.clone();
    novel.target = key("new-target");
    assert_eq!(
        forecast(result.model.as_ref(), &novel, Some(feature)),
        Forecast::OutOfDomain("scope, hypothesis settings or lineage has changed")
    );
    assert_eq!(
        forecast(None, &novel, Some(feature)),
        Forecast::Uncalibrated("no model passed the held-out acceptance gates")
    );
    feature.available_at = 202;
    assert!(matches!(
        forecast(result.model.as_ref(), &dataset.scope, Some(feature)),
        Forecast::Unavailable(_)
    ));
}

#[test]
fn public_macro_training_and_forecast_reject_invalid_transformed_features() {
    let mut dataset = macro_fixture(MacroCase::Aligned);
    let report = walk_forward(&dataset, plan(&FOLDS)).unwrap();
    let mut feature = terminal_research::Feature {
        event_at: report.as_of,
        available_at: report.as_of,
        decision_at: report.as_of,
        signal: Direction::Down,
        value: -1.0,
    };
    ready_probabilities(forecast(
        report.model.as_ref(),
        &dataset.scope,
        Some(feature),
    ));
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.25] {
        feature.value = value;
        assert_eq!(
            forecast(report.model.as_ref(), &dataset.scope, Some(feature)),
            Forecast::Unavailable("missing, stale, invalid or not-yet-known feature")
        );
        dataset.examples[0].feature.signal = feature.signal;
        dataset.examples[0].feature.value = value;
        assert!(matches!(
            walk_forward(&dataset, plan(&FOLDS)),
            Err(Error::Invalid(_))
        ));
    }
}

#[test]
fn macro_hypothesis_can_be_rejected_or_left_insufficient() {
    let inverse = macro_fixture(MacroCase::Reverse);
    let report = walk_forward(&inverse, plan(&FOLDS)).unwrap();
    assert_eq!(report.status, Status::Rejected);
    assert!(report.model.is_none());
    // A fitted classifier can learn the reverse association; the declared
    // positive hypothesis must still be rejected.
    let fold = &report.folds[0];
    assert!(fold.candidate.as_ref().unwrap().brier < fold.baseline.as_ref().unwrap().brier);
    let late = macro_fixture(MacroCase::LateLabel);
    let report = walk_forward(&late, late_label_plan()).unwrap();
    assert_eq!(report.status, Status::Insufficient);
    assert_eq!(report.folds[1].pending_test, 1);
    assert_eq!(
        forecast(
            report.model.as_ref(),
            &late.scope,
            Some(late.examples[0].feature)
        ),
        Forecast::Uncalibrated("no model passed the held-out acceptance gates")
    );
    let mut truncated = macro_fixture(MacroCase::Aligned);
    truncated.covered_until = Some(162);
    let report = walk_forward(&truncated, plan(&FOLDS)).unwrap();
    assert_eq!(report.status, Status::Insufficient);
}

#[test]
fn overlapping_folds_and_evidence_from_the_future_are_rejected() {
    let mut dataset = macro_fixture(MacroCase::Aligned);
    let overlap = [
        FOLDS[0],
        Fold {
            test_from: 110,
            calibrate_from: 85,
            ..FOLDS[1]
        },
    ];
    assert!(walk_forward(&dataset, plan(&overlap)).is_err());
    dataset.examples[0].feature.available_at = dataset.examples[0].feature.decision_at + 1;
    assert!(walk_forward(&dataset, plan(&FOLDS)).is_err());
}

#[test]
fn ema_first_contact_can_break_and_late_level_cannot_retroactively_trigger() {
    let rows = ema_rows(&[
        (100, 101, 99),
        (100, 101, 99),
        (110, 111, 109),
        (99, 112, 95),
        (96, 101, 95),
    ]);
    let bars = observe(&rows);
    let rule = EmaRule {
        period: 2,
        zone: 0,
        rearm_bars: 1,
        horizon_bars: 1,
    };
    let trials = ema_trials(&bars, rule).unwrap();
    assert_eq!(trials.len(), 1);
    let t = trials[0];
    assert!(t.first_attempt && t.approach_from_above && t.broke_on_contact);
    assert_eq!(
        (
            t.example.feature.decision_at,
            t.example.target_at,
            t.example.outcome
        ),
        (4, 5, Direction::Down)
    );
    assert!(ema_trials(&bars[..4], rule).unwrap().is_empty()); // Right-censored outcome.
    let mut late = bars;
    late[2].available_at = 4;
    assert!(ema_trials(&late, rule).unwrap().is_empty());
}

#[test]
fn ema_repeat_requires_a_new_departure_and_small_sample_stays_insufficient() {
    let rows = ema_short_rows();
    let bars = observe(&rows);
    let rule = EMA_SHORT_RULE;
    let trials = ema_trials(&bars, rule).unwrap();
    assert_eq!(
        trials.iter().map(|t| t.first_attempt).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(trials[0].example.outcome, Direction::Up);
    assert_eq!(trials[1].example.outcome, Direction::Down);
    let more_rearm = ema_trials(
        &bars,
        EmaRule {
            rearm_bars: 2,
            ..rule
        },
    )
    .unwrap();
    assert!(more_rearm.is_empty());
    let data = ema_short_dataset(&bars).unwrap();
    let report = walk_forward(&data, plan(&FOLDS)).unwrap();
    assert_eq!(report.definition_version, 2);
    assert_eq!(report.status, Status::Insufficient);
    assert!(report.model.is_none());
}

#[test]
fn ema_rejects_first_test_holding_when_repeated_contacts_hold_instead() {
    let data = ema_rejected_fixture().unwrap();
    let report = walk_forward(&data, ema_rejected_plan()).unwrap();
    assert_eq!(report.status, Status::Rejected);
    assert_eq!(report.effect_range, Some((-1.0, -1.0)));
    assert!(report.model.is_none());
}
