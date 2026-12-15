//! AT-19 / GRF-07 / NFR-02 (shock), round 8.
//! `cargo run --release --offline --locked -p terminal-daemon -j 2 --example intrabar`
//! Times run from the complete normalized input (before SQLite append) through
//! R05 detection. No provider, notification delivery, or UI is measured.

use std::{
    env, fs,
    hint::black_box,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use terminal_application::{
    analyze_v2, fixture,
    journal::{EventMetadata, Finality, JournalEntry, Record, RecoveryJournal},
};
use terminal_runtime::intrabar::{
    Direction, Error, Intrabar, Observation, Origin, Phase, Snapshot, EVENT_TYPE,
};
use terminal_storage::SqliteJournal;

const STREAM: &str = "demo:intrabar:synthetic";
const DAY_OPEN: i64 = 1_704_067_200;
const DAY_CLOSE: i64 = DAY_OPEN + 86_400;
const SAMPLES: usize = 128;
const MAX_ATTEMPTS: usize = SAMPLES * 4;
const RESEARCH_BARS: usize = 12_000;
const RESEARCH_PERIODS: &[i32] = &[9, 21, 50, 100, 200, 233];

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            env::temp_dir().join(format!("terminal-intrabar-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn input(cursor: u64, last: i64) -> JournalEntry {
    let at = DAY_OPEN + i64::try_from(cursor).unwrap();
    assert!(
        (DAY_OPEN..DAY_CLOSE).contains(&at),
        "fixture daily bar must still be open"
    );
    let observation = Observation {
        origin: Origin::Comparable,
        last,
        confirmed_reference: 100,
        prior_scale: Some(5.0),
    };
    JournalEntry {
        record: Record {
            sequence: cursor,
            timestamp: at,
            revision: 1,
            payload: serde_json::to_vec(&observation).unwrap(),
        },
        metadata: Some(EventMetadata {
            event_id: format!("observation/{cursor}"),
            event_type: EVENT_TYPE.into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: at,
            available_at: Some(at),
            source_sequence: Some(cursor),
            causation_id: None,
            correlation_id: None,
            quality: "Demo".into(),
            finality: Finality::Forming,
        }),
    }
}

fn apply(
    journal: &SqliteJournal,
    owner: &mut Intrabar<'_, SqliteJournal>,
    entry: JournalEntry,
) -> Snapshot {
    let cursor = entry.record.sequence;
    journal.append_events(STREAM, &[entry]).unwrap();
    let snapshot = owner
        .apply(cursor)
        .unwrap()
        .expect("next durable observation");
    assert_eq!(snapshot.cursor, cursor);
    snapshot
}

fn finish_recovery(journal: &SqliteJournal, owner: &mut Intrabar<'_, SqliteJournal>, cursor: u64) {
    for (offset, phase) in [
        (1, Phase::Recovery),
        (2, Phase::Recovery),
        (3, Phase::Normal),
    ] {
        let snapshot = apply(journal, owner, input(cursor + offset, 100));
        assert_eq!(snapshot.shock.phase, phase);
        if phase == Phase::Normal {
            assert_eq!(snapshot.shock.direction, None);
            assert!(!snapshot.shock.acknowledged);
        }
    }
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

fn main() {
    let dir = TestDir::new();
    let journal = SqliteJournal::open(dir.0.join("intrabar.sqlite")).unwrap();
    let mut owner = Intrabar::new(&journal, STREAM, 0.5, 2.0, 4.0, 2).unwrap();
    assert_eq!(
        apply(&journal, &mut owner, input(1, 100)).shock.phase,
        Phase::Normal
    );
    assert_eq!(
        apply(&journal, &mut owner, input(2, 89)).shock.phase,
        Phase::Warning
    );
    finish_recovery(&journal, &mut owner, 2);

    let bars = fixture::daily(41, RESEARCH_BARS);
    let started = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let (mut samples, mut attempts) = (Vec::with_capacity(SAMPLES), 0);
    let research_runs = thread::scope(|scope| {
        let (ready, warmed) = mpsc::sync_channel(0);
        let (stop, stop_signal) = mpsc::channel::<()>();
        let (bars, started, completed) = (&bars, &started, &completed);
        let worker = scope.spawn(move || {
            let compute = || {
                black_box(analyze_v2("d1", black_box(bars.as_slice()), RESEARCH_PERIODS).unwrap());
            };
            compute();
            ready.send(()).unwrap();
            while matches!(stop_signal.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                started.fetch_add(1, SeqCst);
                compute();
                completed.fetch_add(1, SeqCst);
            }
        });
        warmed.recv().unwrap();
        let runs_at_start = completed.load(SeqCst);
        while samples.len() < SAMPLES && attempts < MAX_ATTEMPTS {
            attempts += 1;
            let before = owner.snapshot().unwrap();
            assert_eq!(before.shock.phase, Phase::Normal);
            let cursor = before.cursor + 1;
            assert!(
                matches!(owner.apply(cursor + 1), Err(Error::Gap { expected, found })
                if expected == cursor && found == cursor + 1)
            );
            assert_eq!(owner.snapshot(), Some(before));
            let entry = input(cursor, 75);

            let start = Instant::now();
            let in_progress = started.load(SeqCst);
            let done_before = completed.load(SeqCst);
            let detected = apply(&journal, &mut owner, entry);
            let done_by_detection = completed.load(SeqCst);
            let elapsed = start.elapsed();
            // Count samples with a completed calculation inside the measured
            // interval or an invocation demonstrably in flight during it.
            if done_by_detection > done_before || in_progress > completed.load(SeqCst) {
                samples.push(elapsed);
            }
            assert_eq!(detected.shock.phase, Phase::Shock);
            assert_eq!(detected.shock.direction, Some(Direction::Down));
            assert_eq!(detected.shock.normalized_move, Some(-5.0));
            assert!(!detected.shock.acknowledged);
            assert!(detected.available_at < DAY_CLOSE);
            let acknowledged = owner.acknowledge().unwrap();
            assert_eq!(acknowledged.shock.phase, Phase::Shock);
            assert_eq!(acknowledged.cursor, cursor);
            assert!(acknowledged.shock.acknowledged);
            assert!(owner.apply(cursor).unwrap().is_none());
            assert_eq!(owner.snapshot(), Some(acknowledged));
            finish_recovery(&journal, &mut owner, cursor);
        }
        let runs = completed.load(SeqCst) - runs_at_start;
        drop(stop);
        worker.join().unwrap();
        runs
    });
    assert_eq!(
        samples.len(),
        SAMPLES,
        "insufficient samples overlapping research"
    );
    assert!(
        research_runs > 0,
        "research did not complete any analysis during sampling"
    );
    samples.sort_unstable();
    let [p50, p95, p99] = [50, 95, 99].map(|percent| percentile(&samples, percent));
    println!(
        "intrabar: samples={} attempts={attempts} research_runs={research_runs} \
         research_bars={RESEARCH_BARS} p50={p50:?} p95={p95:?} p99={p99:?}",
        samples.len()
    );
    assert!(
        p95 <= Duration::from_secs(1),
        "local shock p95 exceeded 1 s"
    );
}
