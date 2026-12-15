//! Point-in-time live events and macro vintages, with synthetic SQLite data.
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use terminal_application::{
    fixture,
    snapshot::{AnalysisQueries, Binding, Quality, Snapshot},
};
use terminal_research::{
    evaluation::{self, Fold, Plan},
    hypotheses::{Definition, MacroRule},
    Dataset, Direction, Example, Feature, Scope,
};
use terminal_runtime::{
    forecast::{
        EventDispatch, EventKind, EventPermission, EventPolicy, EventReceipt, Inputs, Origin,
        Outcome, TargetSeries, View,
    },
    news::{Extraction, MacroLog, MacroVintage, Namespace, NewsLog},
    ClosedBar, Profile, Runtime,
};
use terminal_storage::SqliteJournal;

const AT: i64 = 1_704_412_800;

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "terminal-event-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn journal(&self) -> SqliteJournal {
        SqliteJournal::open(self.0.join("journal.sqlite")).unwrap()
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn profile() -> Profile {
    Profile {
        binding: Binding {
            namespace: "demo.event".into(),
            instance: "test".into(),
            instrument: "SYN".into(),
            series: "fixture:close".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![2, 21],
        quality: Quality::Demo,
        budget: 64 * 1024 * 1024,
    }
}
fn scope() -> Scope {
    let b = profile().binding;
    Scope {
        target: TargetSeries {
            instrument: b.instrument,
            series: b.series,
            lineage: "fixture/v1".into(),
        },
        timeframe: b.timeframe,
        calendar_revision: "calendar/v1".into(),
        regime: "confirmed".into(),
        definition: Definition::MacroLeadLag(MacroRule {
            factor: TargetSeries {
                instrument: "SYN-M".into(),
                series: "rates".into(),
                lineage: "macro/v1".into(),
            },
            factor_change: terminal_analytics::macro_context::Change::Absolute,
            target_change: terminal_analytics::macro_context::Change::Absolute,
            lag: 1,
            max_age: 1000,
            target_span: 86400,
            threshold: 0.0,
            inverse: false,
        }),
    }
}
fn model(scope: &Scope) -> evaluation::Model {
    let start = AT - 201;
    let dataset = Dataset {
        scope: scope.clone(),
        revision: "training/v1".into(),
        covered_until: Some(AT),
        examples: (0..190)
            .map(|i| {
                let at = start + i;
                let signal = if i % 2 == 0 {
                    Direction::Up
                } else {
                    Direction::Down
                };
                Example {
                    feature: Feature {
                        event_at: at,
                        available_at: at,
                        decision_at: at,
                        signal,
                        value: if signal == Direction::Up { 1.0 } else { -1.0 },
                    },
                    target_at: at + 1,
                    target_available_at: at + 1,
                    outcome: signal,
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
    evaluation::walk_forward(
        &dataset,
        Plan {
            folds: &folds,
            gap: 1,
            as_of: AT - 1,
            min_train: 40,
            min_calibration: 25,
            min_test: 25,
            min_test_per_direction: 10,
            min_brier_gain: 0.02,
            min_effect: 0.5,
        },
    )
    .unwrap()
    .model
    .unwrap()
}
fn feature(at: i64, signal: Direction) -> Feature {
    Feature {
        event_at: at,
        available_at: at,
        decision_at: at,
        signal,
        value: 1.0,
    }
}
fn inputs<'a>(
    snapshot: &'a Snapshot,
    scope: &'a Scope,
    model: &'a evaluation::Model,
    at: i64,
    signal: Direction,
) -> Inputs<'a> {
    Inputs {
        snapshot,
        input_revision: "event-input/v1",
        published_at: at,
        scope,
        model: Some(model),
        feature: (at == AT).then(|| feature(at, signal)),
    }
}
fn extraction(at: i64) -> Extraction {
    Extraction {
        source: "wire".into(),
        item_id: "item".into(),
        item_revision: 1,
        input: "synthetic release".into(),
        input_available_at: at,
        model: "test".into(),
        model_version: "v1".into(),
        prompt_version: "v1".into(),
        output_schema_version: 1,
        output: format!(
            r#"{{"macro_factor":{{"instrument":"SYN-M","series":"rates","lineage":"macro/v1","start_at":{},"end_at":{},"from":10.0,"to":{}}}}}"#,
            at - 86400,
            at,
            if at <= AT + 10 { 9 } else { 11 }
        ),
        completed_at: at,
        available_at: at,
    }
}
fn policy() -> EventPolicy {
    EventPolicy {
        revision: "approved/v1".into(),
        permissions: vec![
            EventPermission {
                kind: EventKind::News,
                namespace: Namespace::Live("main".into()),
                source: "wire".into(),
            },
            EventPermission {
                kind: EventKind::Macro,
                namespace: Namespace::Live("main".into()),
                source: "macro".into(),
            },
        ],
    }
}

#[test]
fn sqlite_live_events_preserve_prior_forecasts_and_technical_snapshot() {
    let dir = TestDir::new();
    let namespace = Namespace::Live("main".into());
    let journal = dir.journal();
    let news = NewsLog::new(&journal, namespace.clone()).unwrap();
    let first = news.record(1, &extraction(AT + 10)).unwrap();
    let research_receipt = NewsLog::new(&journal, Namespace::Research("main".into()))
        .unwrap()
        .record(1, &extraction(AT + 10))
        .unwrap();
    let mut enriched = extraction(AT + 20);
    enriched.model_version = "v2".into();
    let second = news.record(2, &enriched).unwrap();
    let vintage = MacroVintage {
        source: "macro".into(),
        instrument: "SYN-M".into(),
        series: "rates".into(),
        lineage: "macro/v1".into(),
        observation_at: AT - 100,
        vintage: "revision-2".into(),
        value: "5.25".into(),
        received_at: AT + 30,
    };
    let macro_log = MacroLog::new(&journal, namespace).unwrap();
    let macro_receipt = macro_log.record(1, &vintage).unwrap();
    drop(journal);
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    let bars: Vec<_> = fixture::daily(2, 4)
        .into_iter()
        .enumerate()
        .map(|(i, row)| ClosedBar {
            bar: row.bar,
            revision: 1,
            available_at: AT - (3 - i as i64) * 86_400,
        })
        .collect();
    runtime.ingest(&bars[..3]).unwrap();
    runtime.ingest_observed(&bars[3], AT * 1000).unwrap();
    let snapshot = runtime.snapshot().unwrap();
    let scope = scope();
    let model = model(&scope);
    assert!(runtime
        .publish_event_forecast(
            1,
            EventReceipt::News(first.clone()),
            "wire",
            &policy(),
            AT + 10,
            inputs(&snapshot, &scope, &model, AT + 10, Direction::Down),
        )
        .is_err());
    let original = runtime
        .publish_forecast(inputs(&snapshot, &scope, &model, AT, Direction::Up))
        .unwrap();
    let key = original.key.clone();
    assert!(runtime
        .publish_event_forecast(
            1,
            EventReceipt::News(first.clone()),
            "wire",
            &policy(),
            AT + 10,
            Inputs {
                feature: Some(feature(AT + 10, Direction::Up)),
                ..inputs(&snapshot, &scope, &model, AT + 10, Direction::Down)
            },
        )
        .is_err());
    let research_policy = EventPolicy {
        revision: "approved-research".into(),
        permissions: vec![EventPermission {
            kind: EventKind::News,
            namespace: Namespace::Research("main".into()),
            source: "wire".into(),
        }],
    };
    assert!(runtime
        .publish_event_forecast(
            1,
            EventReceipt::News(research_receipt),
            "wire",
            &research_policy,
            AT + 10,
            inputs(&snapshot, &scope, &model, AT + 10, Direction::Down),
        )
        .is_err());
    let trigger = EventReceipt::News(first);
    assert!(runtime
        .publish_event_forecast(
            1,
            trigger.clone(),
            "wire",
            &policy(),
            AT + 9,
            inputs(&snapshot, &scope, &model, AT + 9, Direction::Down)
        )
        .is_err());
    let deny = EventPolicy {
        revision: "denied".into(),
        permissions: vec![],
    };
    assert!(runtime
        .publish_event_forecast(
            1,
            trigger.clone(),
            "wire",
            &deny,
            AT + 10,
            inputs(&snapshot, &scope, &model, AT + 10, Direction::Down)
        )
        .is_err());
    assert!(runtime
        .publish_event_forecast(
            1,
            trigger.clone(),
            "other",
            &policy(),
            AT + 10,
            inputs(&snapshot, &scope, &model, AT + 10, Direction::Down)
        )
        .is_err());
    let event = runtime
        .publish_event_forecast(
            1,
            trigger.clone(),
            "wire",
            &policy(),
            AT + 10,
            inputs(&snapshot, &scope, &model, AT + 10, Direction::Down),
        )
        .unwrap();
    assert!(matches!(event.origin, Origin::Event { previous: 1, .. }));
    assert!(matches!(event.outcome, Outcome::Ready(_)));
    assert_ne!(event.outcome, original.outcome);
    assert_eq!(*runtime.snapshot().unwrap(), *snapshot);
    assert_eq!(
        runtime
            .publish_event_forecast(
                1,
                trigger.clone(),
                "wire",
                &policy(),
                AT + 10,
                inputs(&snapshot, &scope, &model, AT + 10, Direction::Down)
            )
            .unwrap(),
        event
    );
    assert!(runtime
        .publish_event_forecast(
            2,
            trigger,
            "wire",
            &policy(),
            AT + 11,
            inputs(&snapshot, &scope, &model, AT + 11, Direction::Up),
        )
        .is_err());
    assert!(runtime
        .publish_event_forecast(
            2,
            EventReceipt::News(second.clone()),
            "wire",
            &policy(),
            AT + 19,
            inputs(&snapshot, &scope, &model, AT + 19, Direction::Up)
        )
        .is_err());
    let second_event = runtime
        .publish_event_forecast(
            2,
            EventReceipt::News(second),
            "wire",
            &policy(),
            AT + 20,
            inputs(&snapshot, &scope, &model, AT + 20, Direction::Up),
        )
        .unwrap();
    let macro_event = runtime
        .publish_event_forecast(
            3,
            EventReceipt::Macro(macro_receipt),
            "macro",
            &policy(),
            AT + 30,
            inputs(&snapshot, &scope, &model, AT + 30, Direction::Down),
        )
        .unwrap();
    assert_eq!(*runtime.snapshot().unwrap(), *snapshot);
    drop(runtime);
    let runtime = Runtime::open(dir.journal(), profile()).unwrap();
    assert_eq!(*runtime.snapshot().unwrap(), *snapshot);
    for (time, expected) in [
        (AT - 1, None),
        (AT, Some(original.clone())),
        (AT + 9, Some(original.clone())),
        (AT + 10, Some(event.clone())),
        (AT + 20, Some(second_event)),
        (AT + 30, Some(macro_event)),
    ] {
        assert_eq!(
            runtime.replay_forecast(&key, View::KnownAt(time)).unwrap(),
            expected
        );
    }
    assert_eq!(
        runtime.replay_forecast(&key, View::Original).unwrap(),
        Some(original)
    );
    assert_eq!(
        runtime.replay_forecast(&key, View::Revision(2)).unwrap(),
        Some(event)
    );
}

#[test]
fn receipt_dispatch_derives_macro_vintages_and_preserves_confirmed_structure() {
    let dir = TestDir::new();
    let journal = dir.journal();
    let baseline = MacroVintage {
        source: "macro".into(),
        instrument: "SYN-M".into(),
        series: "rates".into(),
        lineage: "macro/v1".into(),
        observation_at: AT + 10 - 86400,
        vintage: "baseline".into(),
        value: "10".into(),
        received_at: AT - 10,
    };
    let baseline_receipt = MacroLog::new(&journal, Namespace::Live("main".into()))
        .unwrap()
        .record(1, &baseline)
        .unwrap();
    drop(journal);
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    let bars: Vec<_> = fixture::daily(2, 9)
        .into_iter()
        .zip([100, 120, 90, 130, 100, 140, 110, 150, 145])
        .enumerate()
        .map(|(i, (row, close))| {
            let mut bar = row.bar;
            bar.date = format!("2023-12-{:02}", 20 + i);
            bar.open = close;
            bar.high = close + 2;
            bar.low = close - 2;
            bar.close = close;
            ClosedBar {
                bar,
                revision: 1,
                available_at: AT - (8 - i as i64) * 86_400,
            }
        })
        .collect();
    runtime.ingest(&bars[..8]).unwrap();
    runtime.ingest_observed(&bars[8], AT * 1000).unwrap();
    let settings = terminal_analytics::Settings {
        pivot_radius: 1,
        ..Default::default()
    };
    let technical = runtime.review_technical_structure(settings).unwrap();
    assert_eq!(technical.regime, terminal_analytics::Regime::Up);
    assert!(technical.high.is_some() && technical.low.is_some());
    let snapshot = runtime.snapshot().unwrap();
    let scope = scope();
    let model = model(&scope);
    let original = runtime
        .publish_forecast(inputs(&snapshot, &scope, &model, AT, Direction::Up))
        .unwrap();
    let policy = policy();
    let request = |at| EventDispatch {
        source: "macro",
        policy: &policy,
        scope: &scope,
        model: Some(&model),
        input_revision: "macro-evidence/v1",
        decision_at: at,
        published_at: at,
    };
    let mut current = MacroVintage {
        observation_at: AT + 10,
        vintage: "first".into(),
        value: "9".into(),
        received_at: AT + 10,
        ..baseline.clone()
    };
    let first = runtime
        .receive_macro(
            Namespace::Live("main".into()),
            2,
            &current,
            Some(baseline_receipt.clone()),
            request(AT + 10),
        )
        .unwrap();
    assert_ne!(first.outcome, original.outcome);
    assert!(matches!(first.outcome, Outcome::Ready(_)));
    assert_eq!(
        runtime.review_technical_structure(settings).unwrap(),
        technical
    );
    assert_eq!(
        runtime
            .receive_macro(
                Namespace::Live("main".into()),
                2,
                &current,
                Some(baseline_receipt.clone()),
                request(AT + 10)
            )
            .unwrap(),
        first
    );
    current.vintage = "revision-2".into();
    current.value = "11".into();
    current.received_at = AT + 20;
    let revised = runtime
        .receive_macro(
            Namespace::Live("main".into()),
            3,
            &current,
            Some(baseline_receipt.clone()),
            request(AT + 20),
        )
        .unwrap();
    assert!(matches!(revised.outcome, Outcome::Unavailable(_)));
    assert_eq!(
        runtime.review_technical_structure(settings).unwrap(),
        technical
    );
    current.vintage = "late-invalid".into();
    current.observation_at = AT + 10 - 86401;
    current.received_at = AT + 30;
    assert!(runtime
        .receive_macro(
            Namespace::Live("main".into()),
            4,
            &current,
            Some(baseline_receipt.clone()),
            request(AT + 30)
        )
        .is_err());
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::KnownAt(AT + 30))
            .unwrap(),
        Some(revised.clone())
    );
    assert_eq!(
        runtime.review_technical_structure(settings).unwrap(),
        technical
    );
    drop(runtime);
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    assert_eq!(
        runtime.review_technical_structure(settings).unwrap(),
        technical
    );
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::KnownAt(AT + 10))
            .unwrap(),
        Some(first)
    );
    current.vintage = "revision-2".into();
    current.observation_at = AT + 10;
    current.received_at = AT + 20;
    assert_eq!(
        runtime
            .receive_macro(
                Namespace::Live("main".into()),
                3,
                &current,
                Some(baseline_receipt),
                request(AT + 20)
            )
            .unwrap(),
        revised
    );
}

#[test]
fn news_dispatch_rejects_bad_evidence_and_exposes_stale_features() {
    let dir = TestDir::new();
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    let bars: Vec<_> = fixture::daily(2, 4)
        .into_iter()
        .enumerate()
        .map(|(i, row)| ClosedBar {
            bar: row.bar,
            revision: 1,
            available_at: AT - (3 - i as i64) * 86_400,
        })
        .collect();
    runtime.ingest(&bars[..3]).unwrap();
    runtime.ingest_observed(&bars[3], AT * 1000).unwrap();
    let snapshot = runtime.snapshot().unwrap();
    let scope = scope();
    let model = model(&scope);
    let original = runtime
        .publish_forecast(inputs(&snapshot, &scope, &model, AT, Direction::Up))
        .unwrap();
    let policy = policy();
    let request = |at| EventDispatch {
        source: "wire",
        policy: &policy,
        scope: &scope,
        model: Some(&model),
        input_revision: "news-factor/v1",
        decision_at: at,
        published_at: at,
    };
    let mut bad = extraction(AT + 10);
    bad.output = bad.output.replace("\"rates\"", "\"other\"");
    assert!(runtime
        .receive_news(Namespace::Live("main".into()), 1, &bad, request(AT + 10))
        .is_err());
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::KnownAt(AT + 10))
            .unwrap(),
        Some(original.clone())
    );
    let mut stale = extraction(AT + 20);
    stale.output = format!(
        r#"{{"macro_factor":{{"instrument":"SYN-M","series":"rates","lineage":"macro/v1","start_at":{},"end_at":{},"from":10.0,"to":9.0}}}}"#,
        AT - 3000,
        AT - 2000
    );
    let stale_result = runtime
        .receive_news(Namespace::Live("main".into()), 2, &stale, request(AT + 20))
        .unwrap();
    assert!(matches!(stale_result.outcome, Outcome::Unavailable(_)));
    let mut future = extraction(AT + 30);
    future.output = future
        .output
        .replace(&(AT + 30).to_string(), &(AT + 31).to_string());
    assert!(runtime
        .receive_news(Namespace::Live("main".into()), 3, &future, request(AT + 30))
        .is_err());
    let valid = extraction(AT + 40);
    let fresh = runtime
        .receive_news(Namespace::Live("main".into()), 4, &valid, request(AT + 40))
        .unwrap();
    assert!(matches!(fresh.outcome, Outcome::Ready(_)));
    drop(runtime);
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::KnownAt(AT + 20))
            .unwrap(),
        Some(stale_result)
    );
    assert_eq!(
        runtime
            .receive_news(Namespace::Live("main".into()), 4, &valid, request(AT + 40))
            .unwrap(),
        fresh
    );
}

#[test]
fn macro_vintage_receipt_is_pinned_to_real_ingestion_and_stream() {
    let dir = TestDir::new();
    let journal = dir.journal();
    let log = MacroLog::new(&journal, Namespace::Live("main".into())).unwrap();
    let mut vintage = MacroVintage {
        source: "macro".into(),
        instrument: "SYN-M".into(),
        series: "gdp".into(),
        lineage: "macro/v1".into(),
        observation_at: AT - 1000,
        vintage: "revised".into(),
        value: "2.0".into(),
        received_at: AT + 100,
    };
    let before = log.pin(AT + 1).unwrap();
    let receipt = log.record(1, &vintage).unwrap();
    assert_eq!(log.replay(&before, &receipt).unwrap(), None);
    assert_eq!(
        log.replay(&log.pin(AT + 99).unwrap(), &receipt).unwrap(),
        None
    );
    let point = log.pin(AT + 100).unwrap();
    assert_eq!(log.replay(&point, &receipt).unwrap(), Some(vintage.clone()));
    assert_eq!(log.record(1, &vintage).unwrap(), receipt);
    vintage.value = "3.0".into();
    vintage.vintage = "next".into();
    vintage.received_at += 100;
    let later = log.record(2, &vintage).unwrap();
    assert_eq!(log.replay(&point, &later).unwrap(), None);
    let research = MacroLog::new(&journal, Namespace::Research("main".into())).unwrap();
    assert!(research.replay(&point, &receipt).is_err());
    drop(journal);
    let journal = dir.journal();
    let log = MacroLog::new(&journal, Namespace::Live("main".into())).unwrap();
    assert_eq!(
        log.replay(&log.pin(AT + 200).unwrap(), &later).unwrap(),
        Some(vintage)
    );
}

#[test]
fn correction_after_live_event_never_replaces_known_live_history() {
    let dir = TestDir::new();
    let journal = dir.journal();
    let receipt = NewsLog::new(&journal, Namespace::Live("main".into()))
        .unwrap()
        .record(1, &extraction(AT + 10))
        .unwrap();
    drop(journal);
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    let bars: Vec<_> = fixture::daily(2, 4)
        .into_iter()
        .enumerate()
        .map(|(i, row)| ClosedBar {
            bar: row.bar,
            revision: 1,
            available_at: AT - (3 - i as i64) * 86_400,
        })
        .collect();
    runtime.ingest(&bars[..3]).unwrap();
    runtime.ingest_observed(&bars[3], AT * 1000).unwrap();
    let snapshot = runtime.snapshot().unwrap();
    let scope = scope();
    let model = model(&scope);
    let original = runtime
        .publish_forecast(inputs(&snapshot, &scope, &model, AT, Direction::Up))
        .unwrap();
    let policy = policy();
    let event = runtime
        .dispatch_receipt(
            EventReceipt::News(receipt),
            EventDispatch {
                source: "wire",
                policy: &policy,
                scope: &scope,
                model: Some(&model),
                input_revision: "event-input/v1",
                decision_at: AT + 10,
                published_at: AT + 10,
            },
        )
        .unwrap();
    let mut correction = bars[1].clone();
    correction.revision = 2;
    correction.available_at = AT + 40;
    correction.bar.close += 1;
    correction.bar.high = correction.bar.high.max(correction.bar.close);
    runtime.ingest(&[correction]).unwrap();
    let change = runtime.snapshot().unwrap().seq;
    let corrected = runtime
        .corrected_forecast_snapshot(&original.key, change)
        .unwrap();
    let revised = runtime
        .recompute_forecast(
            &original.key,
            2,
            change,
            Inputs {
                snapshot: &corrected.snapshot,
                input_revision: "correction/v1",
                published_at: AT + 40,
                scope: &scope,
                model: Some(&model),
                feature: Some(Feature {
                    event_at: AT,
                    available_at: AT + 40,
                    decision_at: AT + 40,
                    signal: Direction::Up,
                    value: 1.0,
                }),
            },
        )
        .unwrap();
    assert!(matches!(
        revised.origin,
        Origin::Retrospective { previous: 2, .. }
    ));
    let request = || EventDispatch {
        source: "wire",
        policy: &policy,
        scope: &scope,
        model: Some(&model),
        input_revision: "post-correction/v1",
        decision_at: AT + 50,
        published_at: AT + 50,
    };
    let next = runtime
        .receive_news(
            Namespace::Live("main".into()),
            2,
            &extraction(AT + 50),
            request(),
        )
        .unwrap();
    assert!(matches!(next.origin, Origin::Event { previous: 3, .. }));
    assert_ne!(next.outcome, event.outcome);
    assert_eq!(
        runtime
            .receive_news(
                Namespace::Live("main".into()),
                2,
                &extraction(AT + 50),
                request()
            )
            .unwrap(),
        next
    );
    drop(runtime);
    let mut runtime = Runtime::open(dir.journal(), profile()).unwrap();
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::KnownAt(AT + 49))
            .unwrap(),
        Some(event)
    );
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::KnownAt(AT + 100))
            .unwrap(),
        Some(next.clone())
    );
    assert_eq!(
        runtime
            .receive_news(
                Namespace::Live("main".into()),
                2,
                &extraction(AT + 50),
                request()
            )
            .unwrap(),
        next
    );
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::Original)
            .unwrap(),
        Some(original.clone())
    );
    assert_eq!(
        runtime
            .replay_forecast(&original.key, View::Corrected)
            .unwrap(),
        Some(revised)
    );
}
