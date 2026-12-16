//! Round 8 / AT-17, AT-52, EVT-07, ANA-07. SQLite reopen; synthetic data only.
#[path = "forecast_replay/archive.rs"]
mod archive;

use std::path::Path;
use terminal_application::{
    fixture,
    journal::Journal,
    snapshot::{AnalysisQueries, Binding, Quality, Snapshot},
};
use terminal_research::{
    evaluation::{self, Fold, Forecast, Model, Plan, Probabilities},
    hypotheses::{Definition, EmaRule},
    Dataset, Direction, Example, Feature, Scope,
};
use terminal_runtime::{
    forecast::{Inputs, Origin, Outcome, TargetSeries, View},
    ClosedBar, Error, Profile, Runtime,
};
use terminal_storage::{memory::MemoryJournal, SqliteJournal};

const DAY: i64 = 86_400;
const EPOCH: i64 = 1_704_153_600;

fn profile() -> Profile {
    Profile {
        binding: Binding {
            namespace: "demo.forecast".into(),
            instance: "test-instance".into(),
            instrument: "SYN".into(),
            series: "fixture:close:unadjusted".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![2, 21],
        quality: Quality::Demo,
        budget: 64 * 1024 * 1024,
    }
}

fn scope(profile: &Profile, horizon_bars: usize) -> Scope {
    Scope {
        target: TargetSeries {
            instrument: profile.binding.instrument.clone(),
            series: profile.binding.series.clone(),
            lineage: "fixture/candles-v1".into(),
        },
        timeframe: profile.binding.timeframe.clone(),
        calendar_revision: "fixture/synthetic-24x7-v1".into(),
        regime: "fixture".into(),
        definition: Definition::EmaTest(EmaRule {
            period: 2,
            zone: 0,
            rearm_bars: 1,
            horizon_bars,
        }),
    }
}

fn model(scope: &Scope, as_of: i64) -> Model {
    let start = as_of - 201;
    let dataset = Dataset {
        scope: scope.clone(),
        revision: "synthetic-balanced-heldout/v1".into(),
        covered_until: Some(as_of),
        examples: (0..190)
            .map(|i| {
                let at = start + i;
                let direction = if i % 2 == 0 {
                    Direction::Up
                } else {
                    Direction::Down
                };
                Example {
                    feature: Feature {
                        event_at: at,
                        available_at: at,
                        decision_at: at,
                        signal: direction,
                        value: 1.0,
                    },
                    target_at: at + 1,
                    target_available_at: at + 1,
                    outcome: direction,
                }
            })
            .collect(),
    };
    let folds = [Fold {
        train_from: start,
        calibrate_from: start + 75,
        test_from: start + 130,
        test_until: start + 185,
    }];
    let report = evaluation::walk_forward(
        &dataset,
        Plan {
            folds: &folds,
            gap: 1,
            as_of,
            min_train: 40,
            min_calibration: 25,
            min_test: 25,
            min_test_per_direction: 10,
            min_brier_gain: 0.02,
            min_effect: 0.5,
        },
    )
    .unwrap();
    assert_eq!(report.status, evaluation::Status::Supported);
    report.model.unwrap()
}

fn candles() -> Vec<ClosedBar> {
    fixture::daily(2, 5)
        .into_iter()
        .zip([100_000, 90_000, 100_000, 120_000, 15_000])
        .enumerate()
        .map(|(i, (row, close))| {
            let mut bar = row.bar;
            bar.open = close;
            bar.high = close + 100;
            bar.low = close - 100;
            bar.close = close;
            ClosedBar {
                bar,
                revision: 1,
                available_at: EPOCH + i as i64 * DAY,
            }
        })
        .collect()
}

fn open(db: &Path) -> Runtime<SqliteJournal> {
    Runtime::open(SqliteJournal::open(db).unwrap(), profile()).unwrap()
}

fn candle_stream(profile: &Profile) -> String {
    let b = &profile.binding;
    let mut stream = format!("candles.v1:{:?}:{}", profile.quality, profile.revision);
    for field in [
        &b.namespace,
        &b.instance,
        &b.instrument,
        &b.series,
        &b.timeframe,
    ] {
        stream.push_str(&format!(":{}:{field}", field.len()));
    }
    stream
}

fn feature(view: &Snapshot, event_at: i64, decision_at: i64) -> Feature {
    let delta = view.close as f64 - view.ema[0].1.unwrap();
    Feature {
        event_at,
        available_at: decision_at,
        decision_at,
        signal: if delta > 0.0 {
            Direction::Up
        } else {
            Direction::Down
        },
        value: delta,
    }
}

fn ready(outcome: &Outcome) -> [u64; 3] {
    let Outcome::Ready(p) = outcome else {
        panic!("expected calibrated forecast, got {outcome:?}")
    };
    [p.down, p.flat, p.up].map(f64::to_bits)
}

fn reference(probabilities: Probabilities) -> [u64; 3] {
    [probabilities.down, probabilities.flat, probabilities.up].map(f64::to_bits)
}

#[test]
fn sqlite_preserves_original_and_two_corrections_across_overlap_and_reference_replay() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("history.sqlite");
    let mut runtime = open(&db);
    let mut bars = candles();
    let scope = scope(&profile(), 1);
    let at = bars[3].available_at;
    let model = model(&scope, at - 1);
    runtime.ingest(&[bars[0].clone(), bars[2].clone()]).unwrap();
    assert_eq!(
        runtime.ingest_observed(&bars[3], at * 1_000 + 240).unwrap(),
        1
    );
    let snapshot = runtime.snapshot().unwrap();
    assert_eq!(snapshot.quality, Quality::Demo);
    let original_input = || Inputs {
        snapshot: &snapshot,
        input_revision: "feature-inputs/v1",
        published_at: at + 2,
        scope: &scope,
        model: Some(&model),
        feature: Some(feature(&snapshot, at, at)),
    };
    let id = snapshot.id();
    let original = runtime.publish_forecast(original_input()).unwrap();
    let key = &original.key;
    assert_eq!(original.origin, Origin::Observed);
    assert_eq!(original.revision, 1);
    assert_eq!(original.snapshot_id, id);
    assert_eq!(
        original.calibration.as_ref().unwrap().dataset_revision,
        model.dataset_revision
    );
    assert_eq!(original.calibration.as_ref().unwrap().validated_at, at - 1);
    assert_eq!(
        original.calibration.as_ref().unwrap().weight().to_bits(),
        model.calibration_weight().to_bits()
    );
    assert_eq!(
        runtime.publish_forecast(original_input()).unwrap(),
        original
    );
    assert!(matches!(
        runtime.publish_forecast(Inputs {
            input_revision: "different",
            ..original_input()
        }),
        Err(Error::Conflict(_))
    ));

    runtime
        .ingest_observed(&bars[4], bars[4].available_at * 1_000)
        .unwrap();
    assert!(runtime.corrected_forecast_snapshot(key, 4).is_err());
    let overlap_at = bars[4].available_at + 1;
    assert_eq!(runtime.configure(1, vec![7, 21], overlap_at).unwrap(), 2);
    let late_seq = runtime.snapshot().unwrap().seq + 1;
    let correction_seq = late_seq + 1;
    bars[1].available_at = overlap_at;
    bars[2].available_at = overlap_at;
    bars[2].revision = 2;
    bars[2].bar.close = 1_000_000;
    bars[2].bar.high = 1_000_100;
    let overlap = &bars[1..3];
    assert_eq!(runtime.ingest(overlap).unwrap(), 2);
    assert_eq!(runtime.ingest(overlap).unwrap(), 0);
    assert_eq!(
        runtime.replay_forecast(key, View::Corrected).unwrap(),
        Some(original.clone())
    );

    let late = runtime.corrected_forecast_snapshot(key, late_seq).unwrap();
    let late_input = || Inputs {
        snapshot: &late.snapshot,
        input_revision: "feature-inputs/late-insert",
        published_at: overlap_at + 1,
        scope: &scope,
        model: Some(&model),
        feature: Some(feature(&late.snapshot, at, late.decision_at)),
    };
    let first = runtime
        .recompute_forecast(key, 1, late_seq, late_input())
        .unwrap();
    assert_eq!(
        first.origin,
        Origin::Retrospective {
            original: 1,
            previous: 1
        }
    );
    let corrected = runtime
        .corrected_forecast_snapshot(key, correction_seq)
        .unwrap();
    assert_eq!(corrected.snapshot.as_of, snapshot.as_of);
    assert_eq!(corrected.snapshot.close, snapshot.close);
    assert_eq!(corrected.snapshot.config_revision, snapshot.config_revision);
    assert_ne!(corrected.id, runtime.snapshot().unwrap().id());
    let corrected_input = || Inputs {
        snapshot: &corrected.snapshot,
        input_revision: "feature-inputs/correction",
        published_at: overlap_at + 1,
        scope: &scope,
        model: Some(&model),
        feature: Some(feature(&corrected.snapshot, at, corrected.decision_at)),
    };
    assert!(runtime
        .recompute_forecast(key, 3, correction_seq, corrected_input())
        .is_err());
    assert!(runtime
        .recompute_forecast(key, 2, late_seq, late_input())
        .is_err());
    let second = runtime
        .recompute_forecast(key, 2, correction_seq, corrected_input())
        .unwrap();
    assert_eq!(
        second.origin,
        Origin::Retrospective {
            original: 1,
            previous: 2
        }
    );
    assert_eq!(second.revision, 3);
    assert_ne!(ready(&second.outcome), ready(&original.outcome));
    drop(runtime);

    let mut runtime = open(&db);
    assert_eq!(runtime.ingest(overlap).unwrap(), 0);
    assert_eq!(
        runtime
            .recompute_forecast(key, 1, late_seq, late_input())
            .unwrap(),
        first
    );
    assert_eq!(
        runtime
            .recompute_forecast(key, 2, correction_seq, corrected_input())
            .unwrap(),
        second
    );
    assert_eq!(
        runtime.replay_forecast(key, View::KnownAt(at + 1)).unwrap(),
        None
    );
    assert_eq!(
        runtime
            .replay_forecast(key, View::KnownAt(overlap_at))
            .unwrap(),
        Some(original.clone())
    );
    assert_eq!(
        runtime.replay_forecast(key, View::Original).unwrap(),
        Some(original.clone())
    );
    assert_eq!(
        runtime.replay_forecast(key, View::Revision(2)).unwrap(),
        Some(first)
    );
    let restored = runtime
        .replay_forecast(key, View::Corrected)
        .unwrap()
        .unwrap();
    assert_eq!(restored, second);
    assert_eq!(ready(&restored.outcome), ready(&second.outcome));
    assert_eq!(
        runtime.replay_forecast(key, View::Revision(4)).unwrap(),
        None
    );

    // Independent chronological replay of the corrected prefix, without Jan 5.
    let mut reference_runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let prefix = bars[..4]
        .iter()
        .cloned()
        .map(|mut bar| {
            bar.available_at = overlap_at;
            bar
        })
        .collect::<Vec<_>>();
    reference_runtime.ingest(&prefix).unwrap();
    let clean = reference_runtime.snapshot().unwrap();
    assert_eq!(clean.ema, corrected.snapshot.ema);
    let Forecast::Ready { probabilities, .. } =
        evaluation::forecast(Some(&model), &scope, Some(feature(&clean, at, overlap_at)))
    else {
        panic!("reference research result was not ready");
    };
    assert_eq!(ready(&restored.outcome), reference(probabilities));
}

#[test]
fn only_observed_current_closes_publish_and_temporal_inputs_cannot_leak() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("causality.sqlite");
    let mut runtime = open(&db);
    let mut bars = candles();
    let scope = scope(&profile(), 1);
    runtime.ingest(&bars[..3]).unwrap();
    let backfill = runtime.snapshot().unwrap();
    let request = |snapshot, scope, model, feature| Inputs {
        snapshot,
        input_revision: "fixture/v1",
        published_at: EPOCH + 10 * DAY,
        scope,
        model,
        feature,
    };
    assert_eq!(
        runtime
            .ingest_observed(&bars[2], bars[2].available_at * 1_000)
            .unwrap(),
        0
    );
    assert!(runtime
        .publish_forecast(request(&backfill, &scope, None, None))
        .is_err());

    let at = bars[3].available_at;
    runtime.ingest_observed(&bars[3], (at + 1) * 1_000).unwrap();
    let snapshot = runtime.snapshot().unwrap();
    let foreign_snapshot = Snapshot {
        quality: Quality::Historical,
        ..(*snapshot).clone()
    };
    assert_eq!(foreign_snapshot.id(), snapshot.id());
    let known_at = at + 1;
    let future = model(&scope, known_at + 1);
    let trained = model(&scope, known_at - 1);
    let on_time = feature(&snapshot, at, known_at);
    let mut foreign_scope = scope.clone();
    foreign_scope.target.series.push_str(":other");
    let mut research_only = scope.clone();
    research_only.definition =
        Definition::Positioning(terminal_research::hypotheses::PositioningRule {
            family: terminal_domain::positioning::Family::new("Si").unwrap(),
            cohort: terminal_domain::positioning::Cohort::PhysicalPerson,
            lookback_seconds: 300,
            max_age_seconds: 360,
            target_span: 300,
            target_change: terminal_analytics::macro_context::Change::Absolute,
            threshold: 0.0,
            inverse: false,
        });
    assert!(matches!(
        runtime.publish_forecast(request(&snapshot, &research_only, None, None)),
        Err(Error::Invalid("research-only hypothesis"))
    ));
    let Definition::Positioning(rule) = &research_only.definition else {
        unreachable!()
    };
    let mut study = research_only.clone();
    study.definition =
        Definition::PositioningStudy(terminal_research::hypotheses::PositioningStudyRule {
            positioning: rule.clone(),
            period: 2,
        });
    assert!(matches!(
        runtime.publish_forecast(request(&snapshot, &study, None, None)),
        Err(Error::Invalid("research-only hypothesis"))
    ));
    for (view, expected, model, feature) in [
        (&*backfill, &scope, Some(&trained), on_time),
        (&foreign_snapshot, &scope, Some(&trained), on_time),
        (&snapshot, &foreign_scope, Some(&trained), on_time),
        (&snapshot, &scope, Some(&future), on_time),
        (
            &snapshot,
            &scope,
            Some(&trained),
            Feature {
                available_at: known_at + 1,
                ..on_time
            },
        ),
        (
            &snapshot,
            &scope,
            Some(&trained),
            Feature {
                decision_at: at,
                ..on_time
            },
        ),
    ] {
        assert!(runtime
            .publish_forecast(request(view, expected, model, Some(feature)))
            .is_err());
    }
    let original = runtime
        .publish_forecast(request(&snapshot, &scope, Some(&trained), None))
        .unwrap();
    assert!(matches!(&original.outcome, Outcome::Unavailable(reason) if !reason.is_empty()));
    assert_eq!(original.decision_at, known_at);
    assert!(runtime
        .replay_forecast(&original.key, View::KnownAt(known_at))
        .unwrap()
        .is_none());

    let mut other_scope = scope.clone();
    other_scope.target.lineage = "other-lineage".into();
    let out_of_domain = runtime
        .publish_forecast(request(
            &snapshot,
            &other_scope,
            Some(&trained),
            Some(on_time),
        ))
        .unwrap();
    assert!(matches!(&out_of_domain.outcome, Outcome::OutOfDomain(reason) if !reason.is_empty()));

    let longer = self::scope(&profile(), 2);
    let uncalibrated = runtime
        .publish_forecast(request(&snapshot, &longer, None, None))
        .unwrap();
    assert!(matches!(&uncalibrated.outcome, Outcome::Uncalibrated(reason) if !reason.is_empty()));
    assert!(uncalibrated.calibration.is_none());

    bars[2].revision = 2;
    bars[2].available_at = known_at + 5;
    runtime.ingest(&bars[2..3]).unwrap();
    let corrected = runtime
        .corrected_forecast_snapshot(&original.key, 5)
        .unwrap();
    let hindsight = feature(&corrected.snapshot, known_at + 2, corrected.decision_at);
    assert!(runtime
        .recompute_forecast(
            &original.key,
            1,
            5,
            request(&corrected.snapshot, &scope, Some(&trained), Some(hindsight))
        )
        .is_err());
    assert!(runtime
        .recompute_forecast(
            &original.key,
            1,
            5,
            request(&corrected.snapshot, &scope, Some(&future), None)
        )
        .is_err());
    assert!(runtime
        .publish_forecast(request(&corrected.snapshot, &scope, None, None))
        .is_err());
    drop(runtime);

    let runtime = open(&db);
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::Corrected)
            .unwrap(),
        Some(original.clone())
    );
    assert_eq!(
        runtime
            .replay_forecast(&out_of_domain.key, View::Original)
            .unwrap(),
        Some(out_of_domain)
    );
    assert_eq!(
        runtime
            .replay_forecast(&uncalibrated.key, View::Original)
            .unwrap(),
        Some(uncalibrated)
    );
    drop(runtime);
    for isolated in [profile(), profile(), profile(), profile()]
        .into_iter()
        .enumerate()
        .map(|(index, mut p)| {
            match index {
                0 => p.binding.namespace.push_str(":other"),
                1 => p.binding.instance.push_str(":other"),
                2 => p.binding.series.push_str(":other"),
                _ => p.quality = Quality::Historical,
            }
            p
        })
    {
        let runtime = Runtime::open(SqliteJournal::open(&db).unwrap(), isolated).unwrap();
        assert!(runtime
            .replay_forecast(&original.key, View::Original)
            .unwrap()
            .is_none());
    }
}

#[test]
fn v1_forecast_archive_is_not_mixed_with_v2_publications() {
    let dir = tempfile::tempdir().unwrap();
    let profile = profile();
    let scope = scope(&profile, 1);
    let bars = candles();
    let at = bars[3].available_at;
    let model = model(&scope, at - 1);
    let source = dir.path().join("source.sqlite");
    let mut runtime = open(&source);
    runtime.ingest(&bars[..3]).unwrap();
    runtime.ingest_observed(&bars[3], at * 1_000).unwrap();
    let snapshot = runtime.snapshot().unwrap();
    let publication = runtime
        .publish_forecast(Inputs {
            snapshot: &snapshot,
            input_revision: "inputs/v1",
            published_at: at,
            scope: &scope,
            model: Some(&model),
            feature: Some(feature(&snapshot, at, at)),
        })
        .unwrap();
    let key = publication.key.clone();
    let candle_stream = candle_stream(&profile);
    let current_stream = format!(
        "forecast.v1:graph.v2:{}:{candle_stream}:{}:bars:1:{}",
        candle_stream.len(),
        key.as_of,
        key.target_lineage
    );
    let old_stream = format!(
        "forecast.v1:{}:{candle_stream}:{}:bars:1:{}",
        candle_stream.len(),
        key.as_of,
        key.target_lineage
    );
    drop(runtime);
    let journal = SqliteJournal::open(&source).unwrap();
    let mut archived = journal.read(&current_stream, 0, 1).unwrap().remove(0);
    let mut payload: serde_json::Value = serde_json::from_slice(&archived.payload).unwrap();
    payload["publication"]["snapshot_id"] = "v1:archived-profile".into();
    archived.payload = serde_json::to_vec(&payload).unwrap();
    drop(journal);

    let db = dir.path().join("forecast-migration.sqlite");
    let mut target = open(&db);
    target.ingest(&bars[..3]).unwrap();
    target.ingest_observed(&bars[3], at * 1_000).unwrap();
    drop(target);
    let journal = SqliteJournal::open(&db).unwrap();
    journal
        .append(&old_stream, std::slice::from_ref(&archived))
        .unwrap();
    drop(journal);

    let mut reopened = open(&db);
    assert!(reopened
        .replay_forecast(&key, View::Original)
        .unwrap()
        .is_none());
    let snapshot = reopened.snapshot().unwrap();
    let current = reopened
        .publish_forecast(Inputs {
            snapshot: &snapshot,
            input_revision: "inputs/v1",
            published_at: at,
            scope: &scope,
            model: Some(&model),
            feature: Some(feature(&snapshot, at, at)),
        })
        .unwrap();
    assert!(current.snapshot_id.starts_with("v2:"));
    assert_eq!(current, publication);
    assert_eq!(
        reopened.replay_forecast(&key, View::Original).unwrap(),
        Some(current)
    );
    drop(reopened);
    let journal = SqliteJournal::open(&db).unwrap();
    assert_eq!(journal.read(&old_stream, 0, 1).unwrap(), [archived]);
}

#[test]
fn graph_v2_legacy_ema_context_replays_without_being_relabelled() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("new.sqlite");
    let db = dir.path().join("legacy.sqlite");
    let bars = candles();
    let at = bars[3].available_at;
    let scope = scope(&profile(), 1);
    let model = model(&scope, at - 1);
    let prepare = |path: &Path| {
        let mut runtime = open(path);
        runtime.ingest(&bars[..3]).unwrap();
        runtime.ingest_observed(&bars[3], at * 1_000).unwrap();
        runtime
    };
    let mut runtime = prepare(&source);
    let snapshot = runtime.snapshot().unwrap();
    let request = || Inputs {
        snapshot: &snapshot,
        input_revision: "inputs/v1",
        published_at: at,
        scope: &scope,
        model: Some(&model),
        feature: Some(feature(&snapshot, at, at)),
    };
    let publication = runtime.publish_forecast(request()).unwrap();
    let key = publication.key.clone();
    drop(runtime);
    let candle_stream = candle_stream(&profile());
    let stream = format!(
        "forecast.v1:graph.v{}:{}:{candle_stream}:{}:bars:1:{}",
        terminal_application::snapshot::GRAPH_VERSION,
        candle_stream.len(),
        key.as_of,
        key.target_lineage
    );
    let source_journal = SqliteJournal::open(&source).unwrap();
    let mut record = source_journal.read(&stream, 0, 1).unwrap().remove(0);
    let mut payload: serde_json::Value = serde_json::from_slice(&record.payload).unwrap();
    assert_eq!(payload["publication"]["context"]["definition_version"], 2);
    assert_eq!(model.definition_version(), 2);
    payload["publication"]["context"]["definition_version"] = 1.into();
    record.payload = serde_json::to_vec(&payload).unwrap();
    drop(source_journal);

    drop(prepare(&db));
    let journal = SqliteJournal::open(&db).unwrap();
    let candles_before = journal.read(&candle_stream, 0, 100).unwrap();
    journal.append(&stream, &[record.clone()]).unwrap();
    drop(journal);
    let mut runtime = open(&db);
    let legacy = runtime
        .replay_forecast(&key, View::Original)
        .unwrap()
        .unwrap();
    assert_eq!(legacy.snapshot_id, publication.snapshot_id);
    assert_eq!(
        serde_json::to_value(&legacy).unwrap()["context"]["definition_version"],
        1
    );
    // A current formula cannot be appended as a retry of the ambiguous v1.
    assert!(matches!(
        runtime.publish_forecast(request()),
        Err(Error::Conflict(_))
    ));
    let mut correction = bars[1].clone();
    correction.revision = 2;
    correction.available_at = at + 1;
    correction.bar.close += 1;
    runtime.ingest(&[correction]).unwrap();
    let change = runtime.snapshot().unwrap().seq;
    let corrected = runtime.corrected_forecast_snapshot(&key, change).unwrap();
    assert!(matches!(
        runtime.recompute_forecast(
            &key,
            1,
            change,
            Inputs {
                snapshot: &corrected.snapshot,
                input_revision: "correction/v2",
                published_at: at + 1,
                scope: &scope,
                model: Some(&model),
                feature: None,
            }
        ),
        Err(Error::Invalid("forecast target definition changed"))
    ));
    drop(runtime);
    let journal = SqliteJournal::open(&db).unwrap();
    assert_eq!(journal.read(&stream, 0, 1).unwrap(), [record]);
    let candles_after = journal.read(&candle_stream, 0, 100).unwrap();
    assert_eq!(&candles_after[..candles_before.len()], candles_before);
}

#[test]
fn sqlite_reload_rejects_bad_links_future_inputs_wrong_binding_and_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let profile = profile();
    let scope = scope(&profile, 1);
    let bars = candles();
    let at = bars[3].available_at;
    let model = model(&scope, at - 1);
    let prepare = |db: &Path| {
        let mut runtime = open(db);
        runtime.ingest(&bars[..3]).unwrap();
        runtime.ingest_observed(&bars[3], at * 1_000).unwrap();
        runtime
    };
    let good = dir.path().join("good.sqlite");
    let mut runtime = prepare(&good);
    let snapshot = runtime.snapshot().unwrap();
    let original = runtime
        .publish_forecast(Inputs {
            snapshot: &snapshot,
            input_revision: "inputs/v1",
            published_at: at,
            scope: &scope,
            model: Some(&model),
            feature: Some(feature(&snapshot, at, at)),
        })
        .unwrap();
    drop(runtime);
    // Intentional low-level journal writes bypass the forecast API, to test
    // validation of persisted evidence rather than only request validation.
    let candle_stream = candle_stream(&profile);
    let key = original.key;
    let stream = format!(
        "forecast.v1:graph.v{}:{}:{candle_stream}:{}:bars:1:{}",
        terminal_application::snapshot::GRAPH_VERSION,
        candle_stream.len(),
        key.as_of,
        key.target_lineage
    );
    let good_record = SqliteJournal::open(&good)
        .unwrap()
        .read(&stream, 0, 1)
        .unwrap()
        .pop()
        .unwrap();
    for (case, expected) in [
        ("bad-link", "forecast original link"),
        ("future", "forecast feature timing or value"),
        ("binding", "forecast record binding or envelope"),
        ("probabilities", "forecast record schema or probabilities"),
        ("definition", "forecast input revision or scope"),
        ("gap", "forecast history continuity"),
    ] {
        let db = dir.path().join(format!("{case}.sqlite"));
        drop(prepare(&db));
        let mut record = good_record.clone();
        let mut payload: serde_json::Value = serde_json::from_slice(&record.payload).unwrap();
        match case {
            "bad-link" => {
                payload["publication"]["origin"] =
                    serde_json::json!({"Retrospective": {"original": 2, "previous": 1}})
            }
            "future" => payload["publication"]["feature"]["available_at"] = (at + 1).into(),
            "binding" => payload["binding"] = "some-other-partition".into(),
            "probabilities" => {
                payload["publication"]["outcome"]["Ready"][0] = f64::NAN.to_bits().into()
            }
            "definition" => payload["publication"]["context"]["definition_version"] = 99.into(),
            "gap" => record.sequence = 2,
            _ => unreachable!(),
        }
        record.payload = serde_json::to_vec(&payload).unwrap();
        SqliteJournal::open(&db)
            .unwrap()
            .append(&stream, &[record])
            .unwrap();
        let error = open(&db).replay_forecast(&key, View::Original).unwrap_err();
        assert!(
            matches!(error, Error::Invalid(message) if message == expected),
            "{case}: {error:?}"
        );
    }
}
