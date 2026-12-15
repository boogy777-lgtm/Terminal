//! Round 8, AI-04: `cargo test -p terminal-daemon --test analyst --locked --offline -j 2`.
use serde_json::{json, Value};
use terminal_application::{
    fixture,
    snapshot::{AnalysisQueries, Binding, Quality, Snapshot},
};
use terminal_research::{
    evaluation::{self, Fold, Model, Plan},
    hypotheses::{Definition, EmaRule},
    Dataset, Direction, Example, Feature, Scope,
};
use terminal_runtime::{
    analyst::{
        Draft, Evidence, Field, ForecastEvidence, ForecastRef, Horizon, Hypothesis, ModelRef,
        SnapshotRef,
    },
    forecast::{self, Inputs, Outcome, Publication, TargetSeries},
    ClosedBar, Error, Profile, Runtime,
};
use terminal_storage::memory::MemoryJournal;

const DAY: i64 = 86_400;
const START: i64 = 1_704_067_200;
const DETECTION_LAG: i64 = 8;
const PUBLICATION_LAG: i64 = 23;

fn empty() -> Runtime<MemoryJournal> {
    Runtime::open(
        MemoryJournal::default(),
        Profile {
            binding: Binding {
                namespace: "demo.analyst".into(),
                instance: "daily".into(),
                instrument: "SYN".into(),
                series: "demo/seed-41/close".into(),
                timeframe: "d1".into(),
            },
            revision: 1,
            periods: vec![3, 35],
            quality: Quality::Demo,
            budget: 64 * 1024 * 1024,
        },
    )
    .unwrap()
}

fn demo(count: usize) -> Runtime<MemoryJournal> {
    let mut runtime = empty();
    let mut bars: Vec<_> = fixture::daily(41, count)
        .into_iter()
        .enumerate()
        .map(|(i, row)| ClosedBar {
            bar: row.bar,
            revision: 1,
            available_at: START + i as i64 * DAY,
        })
        .collect();
    let last = bars.pop().unwrap();
    runtime.ingest(&bars).unwrap();
    runtime
        .ingest_observed(&last, (last.available_at + DETECTION_LAG) * 1_000)
        .unwrap();
    runtime
}

fn message(snapshot: &Snapshot) -> Value {
    json!({
        "snapshot": {
            "id": snapshot.id(),
            "namespace": snapshot.binding.namespace,
            "seq": snapshot.seq,
        },
        "fact": "Close",
        "hypothesis": "Strength",
        "pro": {"Ema": 3},
        "contra": "Rsi",
        "horizon": "NextClose",
        "reconsider_if_changed": "Atr",
    })
}

fn draft(snapshot: &Snapshot) -> Draft {
    serde_json::from_value(message(snapshot)).unwrap()
}

fn rejects(runtime: &Runtime<MemoryJournal>, draft: &Draft, known_at: i64, reason: &'static str) {
    assert!(
        matches!(runtime.analyst_reply(draft, known_at), Err(Error::Invalid(actual)) if actual == reason),
        "expected rejection: {reason}"
    );
}

#[test]
fn current_demo_values_come_from_the_snapshot_with_a_shared_citation() {
    let runtime = demo(32);
    let snapshot = runtime.snapshot().unwrap();
    let request = draft(&snapshot);
    let answer = runtime
        .analyst_reply(&request, snapshot.available_at)
        .unwrap();
    assert_eq!(answer.snapshot, request.snapshot);
    assert_eq!(answer.quality, Quality::Demo);
    assert_eq!(answer.fact, Evidence::Close(snapshot.close));
    assert_eq!(
        answer.fact,
        Evidence::Close(fixture::daily(41, 32)[31].bar.close)
    );
    assert_eq!(answer.hypothesis, Hypothesis::Strength);
    assert_eq!(
        answer.pro,
        Evidence::Ema {
            period: 3,
            value: snapshot.ema[0].1.unwrap(),
        }
    );
    assert_eq!(answer.contra, Evidence::Rsi(snapshot.rsi.unwrap()));
    assert_eq!(
        answer.reconsider_if_changed,
        Evidence::Atr(snapshot.atr.unwrap())
    );
    assert_eq!(answer.horizon, forecast::Horizon::TradingBars(1));
    assert_eq!(answer.forecast, ForecastEvidence::Unavailable);
}

#[test]
fn schema_blocks_injected_values_prose_calculation_and_unicode_lookalikes() {
    let base = message(&demo(32).snapshot().unwrap());
    for (field, value) in [
        ("fact", json!(1_234_567)),
        ("pro", json!({"Ema": {"period": 3, "value": 500}})),
        ("contra", json!("Close / 2")),
        ("fact", json!("Clοse")), // Greek omicron
        ("fact", json!("Close\u{202e}")),
        ("hypothesis", json!("Ninety-nine percent confidence")),
        ("reconsider_if_changed", json!("RSI reaches ٩٠")),
        ("confidence", json!(0.99)),
        ("probabilities", json!([0, 0, 1])),
        ("known_at", json!(i64::MAX)),
        ("horizon", json!({"TradingBars": 600})),
    ] {
        let mut bad = base.clone();
        bad[field] = value;
        assert!(serde_json::from_value::<Draft>(bad).is_err(), "{field}");
    }
    let mut bad = base;
    bad["snapshot"]["confidence"] = json!(0.99);
    assert!(serde_json::from_value::<Draft>(bad).is_err());
}

#[test]
fn rejects_scope_and_cutoff_mismatches_and_distinguishes_missing_fields() {
    let mut runtime = demo(32);
    let snapshot = runtime.snapshot().unwrap();
    let original = draft(&snapshot);
    let at = snapshot.available_at;
    let scope_error = "analyst snapshot scope or cutoff";
    rejects(&empty(), &original, at, "analyst snapshot unavailable");
    rejects(&runtime, &original, at - 1, scope_error);
    for change in [
        |r: &mut SnapshotRef| r.id = "v1:foreign".into(),
        |r: &mut SnapshotRef| r.seq += 1,
        |r: &mut SnapshotRef| r.namespace = "demο.analyst".into(),
    ] {
        let mut bad = original.clone();
        change(&mut bad.snapshot);
        rejects(&runtime, &bad, at, scope_error);
    }
    for (period, reason) in [
        (7, "analyst unsupported EMA period"),
        (35, "analyst EMA warming up"),
    ] {
        let bad = Draft {
            pro: Field::Ema(period),
            ..original.clone()
        };
        rejects(&runtime, &bad, at, reason);
    }
    let short = demo(1);
    let short_snapshot = short.snapshot().unwrap();
    let mut bad = Draft {
        pro: Field::Close,
        ..draft(&short_snapshot)
    };
    rejects(
        &short,
        &bad,
        short_snapshot.available_at,
        "analyst RSI unavailable",
    );
    bad.contra = Field::Close;
    rejects(
        &short,
        &bad,
        short_snapshot.available_at,
        "analyst ATR unavailable",
    );

    runtime
        .configure(runtime.revision(), vec![3, 20], at + 1)
        .unwrap();
    assert_eq!(runtime.snapshot().unwrap().close, snapshot.close);
    rejects(&runtime, &original, at + 1, scope_error);
}

fn scope(snapshot: &Snapshot) -> Scope {
    Scope {
        target: TargetSeries {
            instrument: snapshot.binding.instrument.clone(),
            series: snapshot.binding.series.clone(),
            lineage: "analyst/ema-hold".into(),
        },
        timeframe: snapshot.binding.timeframe.clone(),
        calendar_revision: "demo/calendar".into(),
        regime: "synthetic".into(),
        definition: Definition::EmaTest(EmaRule {
            period: 3,
            zone: 0,
            rearm_bars: 2,
            horizon_bars: 3,
        }),
    }
}

fn accepted_model(scope: &Scope, as_of: i64) -> Model {
    let start = as_of - 576;
    let data = Dataset {
        scope: scope.clone(),
        revision: "analyst-held-out-v1".into(),
        covered_until: Some(as_of),
        examples: (0..48)
            .map(|i| {
                let at = start + i * 12;
                let (signal, outcome) = if i % 3 == 0 {
                    (Direction::Up, Direction::Up)
                } else {
                    (Direction::Down, Direction::Flat)
                };
                Example {
                    feature: Feature {
                        event_at: at,
                        available_at: at,
                        decision_at: at,
                        signal,
                        value: 1.0,
                    },
                    target_at: at + 3,
                    target_available_at: at + 3,
                    outcome,
                }
            })
            .collect(),
    };
    evaluation::walk_forward(
        &data,
        Plan {
            folds: &[Fold {
                train_from: start,
                calibrate_from: start + 192,
                test_from: start + 384,
                test_until: as_of,
            }],
            gap: 1,
            as_of,
            min_train: 12,
            min_calibration: 12,
            min_test: 12,
            min_test_per_direction: 4,
            min_brier_gain: 0.02,
            min_effect: 0.5,
        },
    )
    .unwrap()
    .model
    .expect("synthetic held-out evidence must pass the engine gates")
}

fn publish(
    runtime: &mut Runtime<MemoryJournal>,
    snapshot: &Snapshot,
    scope: &Scope,
    model: Option<&Model>,
) -> Publication {
    let at = snapshot.available_at + DETECTION_LAG;
    runtime
        .publish_forecast(Inputs {
            snapshot,
            input_revision: "observed-feature-v1",
            published_at: snapshot.available_at + PUBLICATION_LAG,
            scope,
            model,
            feature: Some(Feature {
                event_at: snapshot.available_at,
                available_at: at,
                decision_at: at,
                signal: Direction::Up,
                value: 1.0,
            }),
        })
        .unwrap()
}

fn reference(row: &Publication) -> ForecastRef {
    ForecastRef {
        key: row.key.clone(),
        revision: row.revision,
        input_revision: row.input_revision.clone(),
        model: row.calibration.as_ref().map(|model| ModelRef {
            version: model.model_version.clone(),
            dataset_revision: model.dataset_revision.clone(),
            validated_at: model.validated_at,
        }),
        published_at: row.published_at,
    }
}

#[test]
fn only_matching_visible_original_forecast_supplies_probabilities() {
    let mut runtime = demo(32);
    let snapshot = runtime.snapshot().unwrap();
    let scope = scope(&snapshot);
    let model = accepted_model(&scope, snapshot.available_at - 60);
    let row = publish(&mut runtime, &snapshot, &scope, Some(&model));
    let reference = reference(&row);
    let model_ref = reference.model.as_ref().unwrap();
    let mut proposed = message(&snapshot);
    proposed["horizon"] = json!({"OriginalForecast": {
        "key": reference.key,
        "revision": reference.revision,
        "published_at": reference.published_at,
        "input_revision": reference.input_revision,
        "model": {
            "version": model_ref.version,
            "dataset_revision": model_ref.dataset_revision,
            "validated_at": model_ref.validated_at,
        },
    }});
    let original: Draft = serde_json::from_value(proposed.clone()).unwrap();
    proposed["horizon"]["OriginalForecast"]["probabilities"] = json!([0, 0, 1]);
    assert!(serde_json::from_value::<Draft>(proposed).is_err());
    let at = row.published_at;
    rejects(
        &runtime,
        &original,
        at - 1,
        "analyst forecast scope or cutoff",
    );
    let answer = runtime.analyst_reply(&original, at).unwrap();
    assert_eq!(answer.horizon, row.key.horizon);
    assert_eq!(
        answer.forecast,
        ForecastEvidence::Original {
            reference: reference.clone(),
            outcome: row.outcome.clone()
        },
    );
    assert!(matches!(row.outcome, Outcome::Ready(_)));

    for change in [
        |r: &mut ForecastRef| r.revision += 1,
        |r: &mut ForecastRef| r.published_at += 1,
        |r: &mut ForecastRef| r.input_revision.push('!'),
        |r: &mut ForecastRef| r.model.as_mut().unwrap().version.push('!'),
        |r: &mut ForecastRef| r.model.as_mut().unwrap().dataset_revision.push('!'),
        |r: &mut ForecastRef| r.model.as_mut().unwrap().validated_at += 1,
        |r: &mut ForecastRef| r.model = None,
    ] {
        let mut incorrect = reference.clone();
        change(&mut incorrect);
        let bad = Draft {
            horizon: Horizon::OriginalForecast(incorrect),
            ..original.clone()
        };
        rejects(&runtime, &bad, at, "analyst forecast reference mismatch");
    }
    for change in [
        |r: &mut ForecastRef| r.key.horizon = forecast::Horizon::TradingBars(4),
        |r: &mut ForecastRef| r.key.target_lineage = "analyst/ema-hοld".into(),
    ] {
        let mut incorrect = reference.clone();
        change(&mut incorrect);
        let bad = Draft {
            horizon: Horizon::OriginalForecast(incorrect),
            ..original.clone()
        };
        rejects(&runtime, &bad, at, "analyst original forecast not found");
    }
    let mut future = reference.clone();
    future.key.as_of = "2099-12-31".into();
    let bad = Draft {
        horizon: Horizon::OriginalForecast(future),
        ..original.clone()
    };
    rejects(&runtime, &bad, at, "analyst forecast date");

    // Same as-of date, different committed snapshot: the original is now stale.
    runtime
        .configure(runtime.revision(), vec![3, 20], at + 1)
        .unwrap();
    let current = runtime.snapshot().unwrap();
    let bad = Draft {
        horizon: original.horizon,
        ..draft(&current)
    };
    rejects(&runtime, &bad, at + 1, "analyst forecast scope or cutoff");
}

#[test]
fn no_model_retains_unavailable_forecast_evidence_without_confidence() {
    let mut runtime = demo(32);
    let snapshot = runtime.snapshot().unwrap();
    let row = publish(&mut runtime, &snapshot, &scope(&snapshot), None);
    let reference = reference(&row);
    assert!(reference.model.is_none());
    let request = Draft {
        horizon: Horizon::OriginalForecast(reference.clone()),
        ..draft(&snapshot)
    };
    let answer = runtime.analyst_reply(&request, row.published_at).unwrap();
    assert!(matches!(row.outcome, Outcome::Uncalibrated(_)));
    assert_eq!(
        answer.forecast,
        ForecastEvidence::Original {
            reference,
            outcome: row.outcome
        },
    );
}
