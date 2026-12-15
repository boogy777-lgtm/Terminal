//! AT-49 / REC-05 (latest daily candle), round 8.
//! `cargo test --offline --locked -p terminal-daemon --test forming`
//! Windows x64, Rust 1.100.1, workspace-pinned bundled SQLite, synthetic fixture.daily.v1.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use terminal_application::{
    fixture,
    journal::{Finality, HistoryRange, HistoryView, Journal, RecoveryJournal},
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality},
};
use terminal_domain::Bar;
use terminal_runtime::{forming::FormingBar, ClosedBar, Error, Profile, Runtime};
use terminal_storage::{memory::MemoryJournal, SqliteJournal};

const CLOSED: &str = "candles.v1:Historical:1:12:test.forming:5:owner:4:SBER:7:fixture:2:d1";
const FORMING: &str =
    "forming.v1:candles.v1:Historical:1:12:test.forming:5:owner:4:SBER:7:fixture:2:d1";
const AVAILABLE: i64 = 1_706_140_800;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "terminal-daemon-forming-{}-{id}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test directory {}: {error}", path.display()),
            }
        }
    }

    fn database(&self) -> PathBuf {
        self.0.join("journal.sqlite")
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
            namespace: "test.forming".into(),
            instance: "owner".into(),
            instrument: "SBER".into(),
            series: "fixture".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![21],
        quality: Quality::Historical,
        budget: 64 * 1024 * 1024,
    }
}

fn open(path: &Path, profile: &Profile) -> Runtime<SqliteJournal> {
    Runtime::open(SqliteJournal::open(path).unwrap(), profile.clone()).unwrap()
}

fn forming(bar: &Bar, revision: u32, available_at: i64) -> FormingBar {
    let mut bar = bar.clone();
    bar.close *= 2;
    bar.high = bar.close.max(bar.high);
    FormingBar {
        bar,
        revision,
        available_at,
    }
}

#[test]
fn actual_final_replaces_restarted_forming_without_affecting_closed_replay_twice() {
    let dir = TestDir::new();
    let path = dir.database();
    let profile = profile();
    let mut bars: Vec<_> = fixture::daily(2, 25).into_iter().map(|b| b.bar).collect();
    let actual = bars.pop().unwrap();
    let first = forming(&actual, 4, AVAILABLE + 1);
    let mut revised = first.clone();
    revised.bar.volume += 100;
    revised.revision += 1;
    revised.available_at += 1;

    let mut runtime = open(&path, &profile);
    assert_eq!(runtime.reconcile(&bars, AVAILABLE).unwrap(), bars.len());
    let before = runtime.snapshot().unwrap();
    assert!(before.ema[0].1.is_some());
    let mut subscription = runtime.subscribe().unwrap();
    assert!(matches!(subscription.poll().unwrap(), Delivery::Resync(s) if s == before));
    assert!(runtime.stage_forming(&first).unwrap());
    assert_eq!(runtime.pending_forming().unwrap(), Some(first.clone()));
    assert_eq!(runtime.snapshot().unwrap(), before);
    assert!(matches!(subscription.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.bar_count(), bars.len());
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
    drop(runtime);

    let mut runtime = open(&path, &profile);
    assert_eq!(runtime.pending_forming().unwrap(), Some(first.clone()));
    assert!(runtime.stage_forming(&revised).unwrap());
    assert!(!runtime.stage_forming(&revised).unwrap());
    let mut retry = revised.clone();
    retry.available_at += 10;
    assert!(!runtime.stage_forming(&retry).unwrap());
    assert_eq!(runtime.pending_forming().unwrap(), Some(revised.clone()));
    assert_eq!(runtime.snapshot().unwrap(), before);
    drop(runtime);

    let mut runtime = open(&path, &profile);
    let close_at = revised.available_at + 1;
    assert_eq!(runtime.pending_forming().unwrap(), Some(revised));
    let final_batch = std::slice::from_ref(&actual);
    assert_eq!(runtime.reconcile(final_batch, close_at).unwrap(), 1);
    assert_eq!(runtime.reconcile(final_batch, close_at + 10).unwrap(), 0);
    assert!(runtime.pending_forming().unwrap().is_none());
    assert_eq!(runtime.bar_count(), bars.len() + 1);
    let after = runtime.snapshot().unwrap();
    assert_eq!(after.seq, before.seq + 1);
    assert_eq!(after.close, actual.close);
    assert_ne!(after.close, first.bar.close);
    assert_eq!(after.available_at, close_at);
    assert_eq!(
        runtime.historical(before.seq).unwrap().as_ref(),
        Some(before.as_ref())
    );
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
    drop(runtime);

    let mut runtime = open(&path, &profile);
    assert!(runtime.pending_forming().unwrap().is_none());
    assert_eq!(runtime.reconcile(final_batch, close_at + 20).unwrap(), 0);
    assert!(matches!(
        runtime.stage_forming(&forming(&actual, 99, close_at + 21)),
        Err(Error::Conflict(_))
    ));
    assert_eq!(runtime.snapshot().unwrap(), after);
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
    drop(runtime);

    let mut reference = Runtime::open(MemoryJournal::default(), profile).unwrap();
    assert_eq!(reference.reconcile(&bars, AVAILABLE).unwrap(), bars.len());
    assert_eq!(reference.reconcile(final_batch, close_at).unwrap(), 1);
    assert_eq!(reference.snapshot().unwrap(), after);

    let journal = SqliteJournal::open(&path).unwrap();
    assert_eq!(journal.cursor(CLOSED).unwrap(), after.seq);
    assert_eq!(journal.cursor(FORMING).unwrap(), 2);
    let mut entries = Vec::new();
    journal
        .read_events_into(FORMING, 0, 8, &mut entries)
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].record.revision, first.revision);
    assert_eq!(entries[1].record.revision, first.revision + 1);
    assert!(entries.iter().all(|entry| {
        let meta = entry.metadata.as_ref().unwrap();
        meta.finality == Finality::Forming && meta.event_type == "BarUpdated"
    }));
    let prior = entries[0].clone();
    journal
        .history_into(
            FORMING,
            HistoryRange {
                from: prior.record.timestamp,
                to: prior.record.timestamp + 1,
                after: None,
                ingested_through: Some(2),
                view: HistoryView::KnownAt(first.available_at),
            },
            8,
            &mut entries,
        )
        .unwrap();
    assert_eq!(entries, [prior]);
    journal
        .read_events_into(CLOSED, before.seq, 8, &mut entries)
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].record.revision, 1);
    assert_eq!(
        entries[0].metadata.as_ref().unwrap().finality,
        Finality::Final
    );
}

#[test]
fn rollover_requires_the_exact_pending_date_to_close_and_rejects_bad_observations() {
    let dir = TestDir::new();
    let path = dir.database();
    let profile = profile();
    let bars: Vec<_> = fixture::daily(3, 5).into_iter().map(|b| b.bar).collect();
    let pending = forming(&bars[1], 5, AVAILABLE);
    let next = forming(&bars[3], 0, AVAILABLE + 3);
    let mut runtime = open(&path, &profile);
    assert!(runtime.pending_forming().unwrap().is_none());
    assert!(runtime.stage_forming(&pending).unwrap());
    assert!(runtime.snapshot().is_none());

    let mut equal_revision = pending.clone();
    equal_revision.bar.volume += 1;
    for rejected in [
        forming(&bars[0], 10, AVAILABLE + 1),
        forming(&bars[1], 4, AVAILABLE + 1),
        equal_revision,
        next.clone(),
    ] {
        assert!(matches!(
            runtime.stage_forming(&rejected),
            Err(Error::Conflict(_))
        ));
    }
    assert!(matches!(
        runtime.stage_forming(&forming(&bars[1], 6, AVAILABLE - 1)),
        Err(Error::Invalid(_))
    ));
    let mut invalid_date = pending.clone();
    invalid_date.bar.date = "2024-02-30".into();
    let mut invalid_ohlc = pending.clone();
    invalid_ohlc.bar.high = invalid_ohlc.bar.close - 1;
    let mut invalid_volume = pending.clone();
    invalid_volume.bar.volume = -1;
    for invalid in [invalid_date, invalid_ohlc, invalid_volume] {
        assert!(matches!(
            runtime.stage_forming(&invalid),
            Err(Error::Computation(_))
        ));
    }

    assert_eq!(runtime.reconcile(&bars[2..3], AVAILABLE + 1).unwrap(), 1);
    drop(runtime);
    let mut runtime = open(&path, &profile);
    assert_eq!(runtime.pending_forming().unwrap(), Some(pending.clone()));
    assert!(matches!(
        runtime.stage_forming(&next),
        Err(Error::Conflict(_))
    ));
    let close = ClosedBar {
        bar: bars[1].clone(),
        revision: pending.revision,
        available_at: AVAILABLE + 2,
    };
    assert_eq!(runtime.ingest(std::slice::from_ref(&close)).unwrap(), 1);
    assert_eq!(runtime.ingest(&[close]).unwrap(), 0);
    assert!(runtime.pending_forming().unwrap().is_none());
    assert!(matches!(
        runtime.stage_forming(&forming(&bars[0], 10, AVAILABLE + 3)),
        Err(Error::Conflict(_))
    ));
    assert!(runtime.stage_forming(&next).unwrap());
    assert_eq!(runtime.pending_forming().unwrap(), Some(next));
    assert_eq!(runtime.reconcile(&bars[3..4], AVAILABLE + 4).unwrap(), 1);
    assert!(runtime.pending_forming().unwrap().is_none());
    let following = forming(&bars[4], 0, AVAILABLE + 5);
    assert!(runtime.stage_forming(&following).unwrap());
    drop(runtime);
    let runtime = open(&path, &profile);
    assert_eq!(runtime.pending_forming().unwrap(), Some(following));
    assert_eq!(runtime.bar_count(), 3);
    assert_eq!(runtime.snapshot().unwrap().seq, 3);
}

#[test]
fn reopen_resolves_a_durable_final_even_when_its_projection_was_interrupted() {
    let dir = TestDir::new();
    let path = dir.database();
    let profile = profile();
    let bars: Vec<_> = fixture::daily(5, 3).into_iter().map(|b| b.bar).collect();
    let (history, final_batch) = bars.split_at(2);
    let mut runtime = open(&path, &profile);
    assert_eq!(runtime.reconcile(history, AVAILABLE).unwrap(), 2);
    let before = runtime.snapshot().unwrap();
    assert!(runtime
        .stage_forming(&forming(&final_batch[0], 5, AVAILABLE + 1))
        .unwrap());
    drop(runtime);

    // Take the final produced by the real ingress API, and persist only its
    // append in SQLite to model interruption before the checkpoint commits.
    let input = MemoryJournal::default();
    let mut reference = Runtime::open(input.clone(), profile.clone()).unwrap();
    assert_eq!(reference.reconcile(history, AVAILABLE).unwrap(), 2);
    assert_eq!(reference.reconcile(final_batch, AVAILABLE + 2).unwrap(), 1);
    let mut tail = Vec::new();
    input
        .read_events_into(CLOSED, before.seq, 1, &mut tail)
        .unwrap();
    assert_eq!(tail.len(), 1);
    let journal = SqliteJournal::open(&path).unwrap();
    journal.append_events(CLOSED, &tail).unwrap();
    assert_eq!(journal.cursor(CLOSED).unwrap(), before.seq + 1);
    drop(journal);

    let mut runtime = open(&path, &profile);
    assert!(runtime.pending_forming().unwrap().is_none());
    assert_eq!(runtime.snapshot(), reference.snapshot());
    assert_eq!(runtime.reconcile(final_batch, AVAILABLE + 3).unwrap(), 0);
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
}

#[test]
fn forming_and_resolution_are_scoped_to_the_complete_runtime_stream() {
    let dir = TestDir::new();
    let path = dir.database();
    let base = profile();
    let mut variants = [(); 6].map(|()| base.clone());
    variants[0].binding.namespace.push_str(":other");
    variants[1].binding.instance.push_str(":other");
    variants[2].binding.instrument.push_str(":other");
    variants[3].binding.series.push_str(":other");
    variants[4].quality = Quality::Demo;
    variants[5].revision += 1;
    let bars: Vec<_> = fixture::daily(4, 1).into_iter().map(|b| b.bar).collect();
    let pending = forming(&bars[0], 1, AVAILABLE);
    let mut runtime = open(&path, &base);
    assert!(runtime.stage_forming(&pending).unwrap());
    drop(runtime);
    for variant in &variants {
        let mut runtime = open(&path, variant);
        assert!(runtime.pending_forming().unwrap().is_none());
        assert!(runtime.stage_forming(&pending).unwrap());
    }
    let mut runtime = open(&path, &base);
    assert_eq!(runtime.reconcile(&bars, AVAILABLE + 1).unwrap(), 1);
    assert!(runtime.pending_forming().unwrap().is_none());
    drop(runtime);
    for variant in &variants {
        let runtime = open(&path, variant);
        assert_eq!(runtime.pending_forming().unwrap(), Some(pending.clone()));
        assert!(runtime.snapshot().is_none());
    }
}
