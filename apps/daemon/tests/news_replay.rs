use std::{
    fs, io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use terminal_application::{
    fixture,
    journal::{Journal, Record},
    snapshot::{AnalysisQueries, Binding, Quality},
};
use terminal_runtime::{
    news::{Extraction, Namespace, NewsLog, Receipt},
    ClosedBar, Error, Profile, Runtime,
};
use terminal_storage::SqliteJournal;

// Start of 2024-02-19; fixture candle 49 closed on 2024-02-18.
const AS_OF: i64 = 1_708_300_800;
const LIVE_STREAM: &str = "news.v1:live:main";
const RESEARCH_STREAM: &str = "news.v1:research:main";

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("terminal-news-replay-{}-{id}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test directory {}: {error}", path.display()),
            }
        }
    }

    fn open(&self) -> SqliteJournal {
        SqliteJournal::open(self.0.join("journal.sqlite")).unwrap()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live() -> Namespace {
    Namespace::Live("main".into())
}

fn research() -> Namespace {
    Namespace::Research("main".into())
}

fn original() -> Extraction {
    Extraction {
        source: "fixture-wire".into(),
        item_id: "bulletin-7".into(),
        item_revision: 2,
        input: "Synthetic release: rate unchanged.\nSecond line.".into(),
        input_available_at: AS_OF - 9,
        model: "fixture-model".into(),
        model_version: "v1".into(),
        prompt_version: "rates.v4".into(),
        output_schema_version: 1,
        output: "{\n  \"events\": [{\"rate\": \"unchanged\", \"label\": \"ставка\"}]\n}".into(),
        completed_at: AS_OF - 2,
        available_at: AS_OF,
    }
}

#[test]
fn sqlite_reopen_replays_live_inputs_without_replacing_the_original_output() {
    let dir = TestDir::new();
    let original = original();
    let (decision_inputs, original_rows) = {
        let journal = dir.open();
        let live = NewsLog::new(&journal, live()).unwrap();
        let receipt = live.record(1, &original).unwrap();
        let point = live.pin(AS_OF).unwrap();
        assert_eq!(
            live.replay(&point, &receipt).unwrap(),
            Some(original.clone())
        );
        (
            serde_json::to_vec(&(point, receipt)).unwrap(),
            journal.read(LIVE_STREAM, 0, 8).unwrap(),
        )
    };

    let profile = Profile {
        binding: Binding {
            namespace: "live.main".into(),
            instance: "news-control".into(),
            instrument: "fixture".into(),
            series: "fixture:close:unadjusted".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![5, 10, 20],
        quality: Quality::Demo,
        budget: 64 * 1024 * 1024,
    };
    let (at_decision, current, outbox) = {
        let mut owner = Runtime::open(dir.open(), profile.clone()).unwrap();
        let candles: Vec<_> = fixture::daily(41, 50)
            .into_iter()
            .enumerate()
            .map(|(i, timed)| ClosedBar {
                bar: timed.bar,
                revision: 1,
                available_at: AS_OF + (i as i64 - 48) * 86_400,
            })
            .collect();
        assert_eq!(owner.ingest(&candles[..49]).unwrap(), 49);
        let at_decision = owner.snapshot().unwrap();
        assert_eq!(at_decision.available_at, AS_OF);
        assert_eq!(owner.ingest(&candles[49..]).unwrap(), 1);
        let current = owner.snapshot().unwrap();
        assert_eq!(current.seq, at_decision.seq + 1);
        (at_decision, current, owner.pending_alerts(8).unwrap())
    };

    let mut newer = original.clone();
    newer.model_version = "v2".into();
    newer.prompt_version = "rates.v5".into();
    newer.output = r#"{"events":[{"rate":"increased"}]}"#.into();
    newer.completed_at = AS_OF + 10;
    newer.available_at = AS_OF + 11;
    let research_input = {
        let journal = dir.open();
        let research = NewsLog::new(&journal, research()).unwrap();
        assert_eq!(journal.cursor(RESEARCH_STREAM).unwrap(), 0);
        let receipt = research.record(1, &newer).unwrap();
        assert_eq!(research.record(1, &newer).unwrap(), receipt);
        assert_eq!(journal.read(LIVE_STREAM, 0, 8).unwrap(), original_rows);
        serde_json::to_vec(&(research.pin(newer.available_at).unwrap(), receipt)).unwrap()
    };

    {
        let journal = dir.open();
        let live = NewsLog::new(&journal, live()).unwrap();
        let research = NewsLog::new(&journal, research()).unwrap();
        let (point, receipt) = serde_json::from_slice(&decision_inputs).unwrap();
        let (later, research_receipt) = serde_json::from_slice(&research_input).unwrap();
        let research_rows = journal.read(RESEARCH_STREAM, 0, 8).unwrap();
        assert_eq!(research_rows.len(), 1);
        assert_eq!(
            research.replay(&later, &research_receipt).unwrap(),
            Some(newer)
        );
        assert!(live.replay(&point, &research_receipt).is_err());
        assert!(live.replay(&later, &receipt).is_err());
        for _ in 0..2 {
            let restored = live.replay(&point, &receipt).unwrap().unwrap();
            assert_eq!(restored, original);
        }
        assert_eq!(journal.read(LIVE_STREAM, 0, 8).unwrap(), original_rows);
        assert_eq!(journal.read(RESEARCH_STREAM, 0, 8).unwrap(), research_rows);
    }

    let owner = Runtime::open(dir.open(), profile).unwrap();
    assert_eq!(
        owner.historical(at_decision.seq).unwrap().as_ref(),
        Some(at_decision.as_ref())
    );
    assert_eq!(owner.snapshot().unwrap(), current);
    assert_eq!(owner.pending_alerts(8).unwrap(), outbox);
}

#[test]
fn replay_requires_both_durability_and_actual_availability() {
    let dir = TestDir::new();
    let journal = dir.open();
    let live = NewsLog::new(&journal, live()).unwrap();
    let original = original();
    let before_append = live.pin(AS_OF).unwrap();
    let receipt = live.record(1, &original).unwrap();
    assert_eq!(live.replay(&before_append, &receipt).unwrap(), None);
    let not_available = live.pin(original.completed_at).unwrap();
    assert_eq!(live.replay(&not_available, &receipt).unwrap(), None);
    let pinned = live.pin(AS_OF).unwrap();
    assert_eq!(live.record(1, &original).unwrap(), receipt);

    let revised = Extraction {
        item_revision: 3,
        input: "Corrected release.".into(),
        output: r#"{"events":[]}"#.into(),
        ..original.clone()
    };
    assert!(matches!(live.record(1, &revised), Err(Error::Conflict(_))));
    let revision = live.record(2, &revised).unwrap();
    assert_eq!(live.replay(&pinned, &revision).unwrap(), None);
    assert_eq!(live.replay(&pinned, &receipt).unwrap(), Some(original));
    assert_eq!(
        live.replay(&live.pin(AS_OF).unwrap(), &revision).unwrap(),
        Some(revised)
    );
    assert_eq!(journal.cursor(LIVE_STREAM).unwrap(), 2);
}

#[test]
fn rejects_invalid_inputs_and_corrupt_journal_rows() {
    let dir = TestDir::new();
    let journal = dir.open();
    let live = NewsLog::new(&journal, live()).unwrap();
    let original = original();
    assert!(NewsLog::new(&journal, Namespace::Research("\0".into())).is_err());
    assert!(live.record(0, &original).is_err());
    assert!(live.record(2, &original).is_err());
    assert!(live.pin(0).is_err());
    for invalid in [
        Extraction {
            available_at: original.completed_at - 1,
            ..original.clone()
        },
        Extraction {
            completed_at: original.input_available_at - 1,
            ..original.clone()
        },
        Extraction {
            item_revision: 0,
            ..original.clone()
        },
        Extraction {
            prompt_version: " ".into(),
            ..original.clone()
        },
        Extraction {
            output: "{".into(),
            ..original.clone()
        },
        Extraction {
            output: "null".into(),
            ..original.clone()
        },
        Extraction {
            input: "x".repeat(65_537),
            ..original.clone()
        },
        Extraction {
            input: "x\0".repeat(32_768),
            output: format!("[\"{}\"]", "\\".repeat(65_530)),
            ..original.clone()
        },
    ] {
        assert!(live.record(1, &invalid).is_err());
    }
    assert_eq!(journal.cursor(LIVE_STREAM).unwrap(), 0);
    let receipt = live.record(1, &original).unwrap();
    let point = live.pin(AS_OF).unwrap();
    let future = serde_json::json!({"namespace":{"live":"main"},"through":9,"as_of":AS_OF});
    assert!(live
        .replay(&serde_json::from_value(future).unwrap(), &receipt)
        .is_err());
    let valid = journal.read(LIVE_STREAM, 0, 1).unwrap().pop().unwrap();
    for (sequence, timestamp, payload) in [
        (2, AS_OF, b"{".to_vec()),
        (
            3,
            AS_OF,
            serde_json::to_vec(&(1, research(), 3, &original)).unwrap(),
        ),
        (
            4,
            AS_OF + 1,
            serde_json::to_vec(&(1, Namespace::Live("main".into()), 4, &original)).unwrap(),
        ),
        (5, AS_OF, valid.payload),
        (6, AS_OF, vec![b' '; 262_145]),
    ] {
        journal
            .append(
                LIVE_STREAM,
                &[Record {
                    sequence,
                    timestamp,
                    revision: original.item_revision,
                    payload,
                }],
            )
            .unwrap();
        let receipt: Receipt = serde_json::from_value(
            serde_json::json!({"namespace":{"live":"main"},"sequence":sequence}),
        )
        .unwrap();
        assert!(live.replay(&live.pin(AS_OF).unwrap(), &receipt).is_err());
    }
    assert_eq!(live.replay(&point, &receipt).unwrap(), Some(original));
}
