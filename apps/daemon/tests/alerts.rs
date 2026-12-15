//! AT-42 / REC-10, round 8. `cargo test --offline --locked -j 2 -p terminal-daemon --test alerts`
//! Windows x64, Rust 1.100.1, workspace-pinned bundled SQLite, synthetic fixture.daily.v1.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use terminal_application::{
    analyze_reviewed_v1, fixture,
    journal::{
        ApplyOutcome, Checkpoint, HistoryRange, Journal, JournalEntry, JournalError, OutboxMessage,
        ProjectionKey, Record, RecoveryJournal,
    },
    snapshot::{AnalysisQueries, Binding, Quality},
    ObservationKind, ReviewedSeries,
};
use terminal_domain::multiscale::TimedBar;
use terminal_protocol::alerts::{self, OwnerAlert};
use terminal_runtime::{ClosedBar, Error, Profile, Runtime, BATCH};
use terminal_storage::{memory::MemoryJournal, SqliteJournal};

const DETECTED_AT: i64 = 1_600_000_000_123;
const DOWN: usize = 279;
const UP: usize = 280;
const STREAM: &str = "candles.v1:Demo:1:4:demo:5:owner:4:SBER:18:fixture.daily.v1:1:2:d1";
const REVIEW_PERIODS: [i32; 2] = [50, 21];
type Result<T> = std::result::Result<T, JournalError>;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "terminal-daemon-alerts-{}-{id}",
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
            namespace: "demo".into(),
            instance: "owner".into(),
            instrument: "SBER".into(),
            series: "fixture.daily.v1:1".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![21],
        quality: Quality::Demo,
        budget: 64 * 1024 * 1024,
    }
}

fn events(count: usize) -> Vec<ClosedBar> {
    fixture::daily(1, count)
        .into_iter()
        .enumerate()
        .map(|(i, b)| ClosedBar {
            bar: b.bar,
            revision: 1,
            available_at: 1_704_153_600 + i as i64 * 86_400,
        })
        .collect()
}

fn open(path: &Path, profile: &Profile) -> Runtime<SqliteJournal> {
    Runtime::open(SqliteJournal::open(path).unwrap(), profile.clone()).unwrap()
}

fn ingest_all(runtime: &mut Runtime<impl RecoveryJournal>, events: &[ClosedBar]) {
    for batch in events.chunks(BATCH) {
        assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
    }
}

fn read_alerts(runtime: &Runtime<impl RecoveryJournal>, limit: usize) -> Vec<OwnerAlert> {
    let snapshot = runtime.snapshot().unwrap();
    let pending = runtime.pending_alerts(limit).unwrap();
    let page = alerts::encode(&snapshot, &pending).unwrap();
    alerts::decode(&page, &snapshot).unwrap().alerts
}

fn review_daily(events: &[ClosedBar]) -> ReviewedSeries {
    let bars: Vec<_> = events
        .iter()
        .map(|event| TimedBar {
            bar: event.bar.clone(),
            minute: 0,
        })
        .collect();
    analyze_reviewed_v1("d1", &bars, &REVIEW_PERIODS)
        .unwrap()
        .pop()
        .unwrap()
}

fn reviewed_crossings(review: &ReviewedSeries) -> Vec<(&str, &'static str)> {
    review
        .brief
        .as_ref()
        .unwrap()
        .events
        .iter()
        .rev()
        .filter_map(|event| {
            let kind = match event.kind {
                ObservationKind::CrossUp => "EMA21_UP",
                ObservationKind::CrossDown => "EMA21_DOWN",
                ObservationKind::BreakHigh
                | ObservationKind::BreakLow
                | ObservationKind::Volume => return None,
            };
            Some((
                review.series.points[event.index].bar.bar.date.as_str(),
                kind,
            ))
        })
        .collect()
}

fn observed_crossings(alerts: &[OwnerAlert]) -> Vec<(&str, &str)> {
    alerts
        .iter()
        .map(|alert| (alert.date.as_str(), alert.kind.as_str()))
        .collect()
}

#[test]
fn observed_fixture_alerts_are_ordered_and_retries_and_backdating_are_distinct() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let events = events(UP);
    // Review covers the last 20 input bars, exactly the observed segment.
    let observed_start = UP - 20;
    ingest_all(&mut runtime, &events[..observed_start]);
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
    for (index, event) in events.iter().enumerate().skip(observed_start) {
        assert_eq!(
            runtime
                .ingest_observed(event, DETECTED_AT + index as i64)
                .unwrap(),
            1
        );
    }
    let alerts = read_alerts(&runtime, 8);
    let observed: Vec<_> = alerts
        .iter()
        .map(|alert| {
            (
                alert.cursor,
                alert.instrument.as_str(),
                alert.date.as_str(),
                alert.kind.as_str(),
                alert.detected_at,
            )
        })
        .collect();
    assert_eq!(
        observed,
        [
            (
                DOWN as u64,
                "SBER",
                "2024-10-05",
                "EMA21_DOWN",
                DETECTED_AT + DOWN as i64 - 1
            ),
            (
                UP as u64,
                "SBER",
                "2024-10-06",
                "EMA21_UP",
                DETECTED_AT + UP as i64 - 1
            ),
        ]
    );
    assert_eq!(
        reviewed_crossings(&review_daily(&events)),
        observed_crossings(&alerts)
    );
    assert_eq!(read_alerts(&runtime, 1), alerts[..1]);
    assert_eq!(
        runtime
            .ingest_observed(&events[DOWN - 1], DETECTED_AT + 900)
            .unwrap(),
        0
    );

    let mut correction = events[DOWN - 1].clone();
    correction.revision += 1;
    correction.bar.volume += 1;
    correction.available_at = events[UP - 1].available_at;
    assert!(matches!(
        runtime.ingest_observed(&correction, DETECTED_AT),
        Err(Error::Conflict(_))
    ));
    let mut late = events[UP - 1].clone();
    late.bar.date = "2023-12-31".into();
    assert!(matches!(
        runtime.ingest_observed(&late, DETECTED_AT),
        Err(Error::Invalid(_))
    ));
    assert_eq!(runtime.snapshot().unwrap().seq, UP as u64);
    assert_eq!(read_alerts(&runtime, 8), alerts);
}

fn assert_price_path(seed: i64, closes: &[i64], expected: &[(usize, &str)]) -> ReviewedSeries {
    const SEED_BARS: usize = 50;
    let mut inputs = events(SEED_BARS + closes.len());
    let prices = std::iter::repeat_n(seed, SEED_BARS).chain(closes.iter().copied());
    let mut profile = profile();
    profile.periods = REVIEW_PERIODS.to_vec();
    let mut runtime = Runtime::open(MemoryJournal::default(), profile).unwrap();
    for (input, close) in inputs.iter_mut().zip(prices) {
        input.bar.open = close;
        input.bar.high = close;
        input.bar.low = close;
        input.bar.close = close;
        assert_eq!(runtime.ingest_observed(input, DETECTED_AT).unwrap(), 1);
    }

    let expected: Vec<_> = expected
        .iter()
        .map(|&(index, kind)| (inputs[SEED_BARS + index].bar.date.as_str(), kind))
        .collect();
    let review = review_daily(&inputs);
    assert_eq!(reviewed_crossings(&review), expected);
    assert_eq!(observed_crossings(&read_alerts(&runtime, 8)), expected);
    review
}

#[test]
fn touching_ema21_is_silent_and_leaving_it_crosses_in_both_paths() {
    let review = assert_price_path(
        100,
        &[111, 101, 90, 100, 111, 100],
        &[
            (0, "EMA21_UP"),
            (2, "EMA21_DOWN"),
            (4, "EMA21_UP"),
            (5, "EMA21_DOWN"),
        ],
    );
    assert_eq!(review.series.points[51].ema[1], Some(101.0));
    assert_eq!(review.series.points[53].ema[1], Some(100.0));
    let ema = review.series.points[55].ema[1].unwrap();
    assert!(100.0 < ema && ema < 101.0);
}

#[test]
fn large_close_crossings_match_review_without_rounding_the_close() {
    let base = (1_i64 << 53) + 4;
    assert_price_path(
        base,
        &[base - 1, base + 1],
        &[(0, "EMA21_DOWN"), (1, "EMA21_UP")],
    );

    // The initial EMA rounds above every possible close. In particular, a
    // one-step dip from MAX must not create a down cross from false equality.
    let max = i64::MAX;
    let review = assert_price_path(
        max,
        &[max - 1_024, max, max - 16_384, max, 1],
        &[(3, "EMA21_UP"), (4, "EMA21_DOWN")],
    );
    let rounded = (1_u64 << 63) as f64;
    assert_eq!(review.series.points[49].ema[1], Some(rounded));
    assert_eq!(review.series.points[50].ema[1], Some(rounded));
}

#[test]
fn warmup_and_historical_paths_do_not_emit_alerts() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let mut first = events(22);
    for event in &mut first[..20] {
        event.bar.open = 100;
        event.bar.high = 100;
        event.bar.low = 100;
        event.bar.close = 100;
    }
    for event in &mut first[20..] {
        event.bar.open = 110;
        event.bar.high = 110;
        event.bar.low = 110;
        event.bar.close = 110;
    }
    first[21].bar.low = 90;
    first[21].bar.close = 90;
    for event in &first[..21] {
        assert_eq!(runtime.ingest_observed(event, DETECTED_AT).unwrap(), 1);
    }
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
    assert_eq!(runtime.ingest_observed(&first[21], DETECTED_AT).unwrap(), 1);
    assert_eq!(read_alerts(&runtime, 8)[0].kind, "EMA21_DOWN");

    let mut history_profile = profile();
    history_profile.periods.push(50);
    let mut history = Runtime::open(MemoryJournal::default(), history_profile).unwrap();
    let inputs = events(UP);
    ingest_all(&mut history, &inputs[..DOWN]);
    assert_eq!(
        history
            .reconcile(&[inputs[UP - 1].bar.clone()], inputs[UP - 1].available_at)
            .unwrap(),
        1
    );
    assert_eq!(
        history
            .ingest_observed(&inputs[DOWN - 1], DETECTED_AT)
            .unwrap(),
        0
    );
    let mut correction = inputs[UP - 1].bar.clone();
    correction.volume += 1;
    let received_at = inputs[UP - 1].available_at + 1;
    assert_eq!(history.reconcile(&[correction], received_at).unwrap(), 1);
    let mut backfill = inputs[0].clone();
    backfill.bar.date = "2023-12-31".into();
    backfill.available_at = received_at + 1;
    assert_eq!(history.ingest(&[backfill]).unwrap(), 1);
    assert_eq!(
        history.historical(DOWN as u64).unwrap().unwrap().seq,
        DOWN as u64
    );
    let report = history.recovery_report(0, received_at + 1).unwrap();
    assert!(String::from_utf8_lossy(&report).contains("retrospectively_reconstructed"));
    assert!(history.pending_alerts(8).unwrap().is_empty());
}

#[test]
fn sqlite_pending_page_follows_the_open_stream_not_just_its_namespace() {
    let dir = TestDir::new();
    let db = dir.database();
    let left = profile();
    let mut right = left.clone();
    right.binding.instance = "other-owner".into();
    let inputs = events(UP);

    let mut runtime = open(&db, &left);
    ingest_all(&mut runtime, &inputs[..DOWN - 1]);
    runtime
        .ingest_observed(&inputs[DOWN - 1], DETECTED_AT)
        .unwrap();
    let left_only = runtime.pending_alerts(1).unwrap();
    assert_eq!(left_only.len(), 1);
    drop(runtime);

    let mut runtime = open(&db, &right);
    assert!(runtime.pending_alerts(1).unwrap().is_empty());
    ingest_all(&mut runtime, &inputs[..DOWN - 1]);
    runtime
        .ingest_observed(&inputs[DOWN - 1], DETECTED_AT + 1)
        .unwrap();
    let right_only = runtime.pending_alerts(1).unwrap();
    assert_eq!(right_only.len(), 1);
    assert_ne!(left_only[0].id, right_only[0].id);
    assert_eq!(read_alerts(&runtime, 1)[0].detected_at, DETECTED_AT + 1);
    drop(runtime);

    assert_eq!(open(&db, &left).pending_alerts(8).unwrap(), left_only);
    assert_eq!(open(&db, &right).pending_alerts(8).unwrap(), right_only);
}

#[test]
fn legacy_checkpoint_is_a_seed_not_a_source_of_new_alerts() {
    let dir = TestDir::new();
    let db = dir.database();
    let profile = profile();
    let inputs = events(UP);
    {
        let journal = TestJournal(
            SqliteJournal::open(&db).unwrap(),
            CommitBehavior::LegacyNamespace,
        );
        let mut runtime = Runtime::open(journal, profile.clone()).unwrap();
        ingest_all(&mut runtime, &inputs[..DOWN]);
    }

    let mut incompatible = profile.clone();
    incompatible.periods = vec![50];
    assert!(matches!(
        Runtime::open(SqliteJournal::open(&db).unwrap(), incompatible),
        Err(Error::Invalid("incompatible generation or seed"))
    ));

    let mut runtime = open(&db, &profile);
    assert_eq!(runtime.snapshot().unwrap().seq, DOWN as u64);
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
    runtime
        .ingest_observed(&inputs[UP - 1], DETECTED_AT)
        .unwrap();
    let alerts = read_alerts(&runtime, 8);
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].cursor, UP as u64);
    assert_eq!(alerts[0].kind, "EMA21_UP");
}

#[test]
fn sqlite_rollback_and_restart_recover_the_exact_alert_once() {
    let dir = TestDir::new();
    let db = dir.database();
    let baseline_db = dir.0.join("baseline.sqlite");
    let profile = profile();
    let inputs = events(DOWN);
    let expected = {
        let mut baseline = open(&baseline_db, &profile);
        ingest_all(&mut baseline, &inputs[..DOWN - 1]);
        baseline
            .ingest_observed(&inputs[DOWN - 1], DETECTED_AT)
            .unwrap();
        let outbox = baseline.pending_alerts(8).unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(read_alerts(&baseline, 8)[0].detected_at, DETECTED_AT);
        outbox
    };

    {
        let journal = TestJournal(
            SqliteJournal::open(&db).unwrap(),
            CommitBehavior::AbortAlert,
        );
        let mut runtime = Runtime::open(journal, profile.clone()).unwrap();
        ingest_all(&mut runtime, &inputs[..DOWN - 1]);
        let err = runtime
            .ingest_observed(&inputs[DOWN - 1], DETECTED_AT)
            .unwrap_err();
        assert!(
            matches!(&err, Error::Storage(reason) if reason.contains("outbox ID reused")),
            "{err}"
        );
        assert_eq!(runtime.snapshot().unwrap().seq, DOWN as u64 - 1);
        assert!(runtime.pending_alerts(8).unwrap().is_empty());
        assert!(matches!(
            runtime.ingest_observed(&inputs[DOWN - 1], DETECTED_AT + 1),
            Err(Error::Closed)
        ));
    }

    {
        let mut runtime = open(&db, &profile);
        assert_eq!(runtime.snapshot().unwrap().seq, DOWN as u64);
        assert_eq!(runtime.pending_alerts(8).unwrap(), expected);
        assert_eq!(
            runtime
                .ingest_observed(&inputs[DOWN - 1], DETECTED_AT + 1)
                .unwrap(),
            0
        );
    }

    {
        let runtime = open(&db, &profile);
        assert_eq!(runtime.pending_alerts(8).unwrap(), expected);
    }
    let journal = SqliteJournal::open(&db).unwrap();
    journal
        .acknowledge_outbox(&format!("daily-alerts.v1:{STREAM}"), &expected[0].id)
        .unwrap();
    drop(journal);
    let runtime = open(&db, &profile);
    assert!(runtime.historical(DOWN as u64 - 1).unwrap().is_some());
    runtime
        .recovery_report(0, inputs[DOWN - 1].available_at)
        .unwrap();
    assert!(runtime.pending_alerts(8).unwrap().is_empty());
}

enum CommitBehavior {
    LegacyNamespace,
    /// Abort inside SQLite after inserting both the checkpoint and the alert.
    AbortAlert,
}

struct TestJournal(SqliteJournal, CommitBehavior);

impl Journal for TestJournal {
    fn append(&self, stream: &str, records: &[Record]) -> Result<()> {
        self.0.append(stream, records)
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>> {
        self.0.read(stream, after, limit)
    }

    fn cursor(&self, stream: &str) -> Result<u64> {
        self.0.cursor(stream)
    }
}

impl RecoveryJournal for TestJournal {
    fn append_events(&self, stream: &str, events: &[JournalEntry]) -> Result<()> {
        self.0.append_events(stream, events)
    }

    fn read_events_into(
        &self,
        stream: &str,
        after: u64,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<()> {
        self.0.read_events_into(stream, after, limit, out)
    }

    fn history_into(
        &self,
        stream: &str,
        range: HistoryRange,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<()> {
        self.0.history_into(stream, range, limit, out)
    }

    fn checkpoint(
        &self,
        key: &ProjectionKey,
        at_or_before: Option<u64>,
    ) -> Result<Option<Checkpoint>> {
        self.0.checkpoint(key, at_or_before)
    }

    fn commit(
        &self,
        key: &ProjectionKey,
        expected: u64,
        checkpoint: &Checkpoint,
        outbox: &[OutboxMessage],
    ) -> Result<ApplyOutcome> {
        match self.1 {
            CommitBehavior::LegacyNamespace => {
                assert!(outbox.is_empty());
                let legacy = ProjectionKey {
                    namespace: "demo".into(),
                    ..key.clone()
                };
                self.0.commit(&legacy, expected, checkpoint, outbox)
            }
            CommitBehavior::AbortAlert => {
                if let Some(first) = outbox.first() {
                    let mut messages = outbox.to_vec();
                    messages.push(OutboxMessage {
                        id: first.id.clone(),
                        payload: vec![0],
                    });
                    self.0.commit(key, expected, checkpoint, &messages)
                } else {
                    self.0.commit(key, expected, checkpoint, outbox)
                }
            }
        }
    }

    fn pending_outbox(&self, namespace: &str, limit: usize) -> Result<Vec<OutboxMessage>> {
        self.0.pending_outbox(namespace, limit)
    }

    fn acknowledge_outbox(&self, namespace: &str, id: &str) -> Result<()> {
        self.0.acknowledge_outbox(namespace, id)
    }
}
