//! AT-09/23/83 (round 8), Windows x64, Rust 1.100.1, bundled libsqlite3-sys 0.35.0.
//! `cargo test -j 2 --locked --offline -p terminal-daemon --test activation`

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_application::{
    fixture,
    journal::{Journal, JournalError, ProjectionKey, RecoveryJournal},
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality},
};
use terminal_protocol::{alerts, encode};
use terminal_runtime::{ClosedBar, Error, Profile, Runtime, BATCH};
use terminal_storage::SqliteJournal;

const SEED: [i32; 5] = [9, 21, 50, 100, 200];
const ACTIVE: [i32; 5] = [9, 21, 50, 100, 233];
const HISTORY: usize = 260;
const STREAM: &str = "candles.v1:Demo:1:4:demo:4:left:4:SBER:18:fixture.daily.v1:1:2:d1";

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "terminal-activation-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(path: &Path, profile: &Profile) -> Runtime<SqliteJournal> {
    Runtime::open(SqliteJournal::open(path).unwrap(), profile.clone()).unwrap()
}

fn profile(budget: usize) -> Profile {
    Profile {
        binding: Binding {
            namespace: "demo".into(),
            instance: "left".into(),
            instrument: "SBER".into(),
            series: "fixture.daily.v1:1".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: SEED.to_vec(),
        quality: Quality::Demo,
        budget,
    }
}

// Evaluate the expanded weighted sum, not the production EMA recurrence.
fn reference_ema(bars: &[ClosedBar], period: usize) -> f64 {
    let (seed, tail) = bars.split_at(period);
    let sma = seed.iter().map(|input| input.bar.close).sum::<i64>() as f64 / period as f64;
    let alpha = 2.0 / (period as f64 + 1.0);
    let decay = 1.0 - alpha;
    sma * decay.powi(tail.len() as i32)
        + tail
            .iter()
            .rev()
            .enumerate()
            .map(|(lag, input)| alpha * decay.powi(lag as i32) * input.bar.close as f64)
            .sum::<f64>()
}

#[test]
fn warmed_generation_is_atomically_shared_isolated_and_replayable() {
    let dir = TestDir::new();
    let db = dir.0.join("owner.sqlite");
    let left = profile(64 * 1024 * 1024);
    let mut right = left.clone();
    right.binding.instance = "right".into();
    let input: Vec<_> = fixture::daily(1, HISTORY + 2)
        .into_iter()
        .enumerate()
        .map(|(i, timed)| {
            let close = match i {
                i if i == HISTORY - 1 => 80_000,
                HISTORY => 125_000,
                i if i == HISTORY + 1 => 75_000,
                i => 100_000 + i as i64 * 55 + (i % 7) as i64 * 150,
            };
            let mut bar = timed.bar;
            (bar.open, bar.high, bar.low, bar.close) = (close, close, close, close);
            ClosedBar {
                bar,
                revision: 1,
                available_at: 1_704_153_600 + i as i64 * 86_400,
            }
        })
        .collect();
    let history = &input[..HISTORY];
    let ingest_history = |runtime: &mut Runtime<SqliteJournal>| {
        for batch in history.chunks(BATCH) {
            assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
        }
        assert!(runtime.pending_alerts(8).unwrap().is_empty());
    };
    let right_before = {
        let mut runtime = open(&db, &right);
        ingest_history(&mut runtime);
        runtime.snapshot().unwrap()
    };
    let mut runtime = open(&db, &left);
    assert!(runtime.snapshot().is_none());
    ingest_history(&mut runtime);
    let (up, down) = (&input[HISTORY], &input[HISTORY + 1]);
    let detect = |bar: &ClosedBar| bar.available_at * 1000 + 1;
    assert_eq!(runtime.ingest_observed(up, detect(up)).unwrap(), 1);
    let before = runtime.snapshot().unwrap();
    let previous_alerts = runtime.pending_alerts(8).unwrap();
    assert_eq!(previous_alerts.len(), 1);
    assert_eq!(
        before
            .ema
            .iter()
            .map(|&(period, _)| period)
            .collect::<Vec<_>>(),
        SEED
    );
    let mut subscribers = [runtime.subscribe().unwrap(), runtime.subscribe().unwrap()];
    for sub in &mut subscribers {
        assert!(matches!(sub.poll().unwrap(), Delivery::Resync(s) if Arc::ptr_eq(&s, &before)));
    }

    let at = before.available_at + 1;
    let rev = runtime
        .configure(before.config_revision, ACTIVE.to_vec(), at)
        .unwrap();
    assert_eq!(rev, before.config_revision + 1);
    let active = runtime.snapshot().unwrap();
    let ema233 = active
        .ema
        .last()
        .unwrap()
        .1
        .expect("EMA233 must already be warm");
    let expected_ema = reference_ema(&input[..=HISTORY], 233);
    assert!(
        (ema233 - expected_ema).abs() < 1e-8,
        "EMA233: expected {expected_ema}, got {ema233}"
    );
    let mut expected = before.as_ref().clone();
    expected.seq += 1;
    expected.config_revision = rev;
    expected.available_at = at;
    expected.ema[4] = (233, Some(ema233));
    assert_eq!(
        *active, expected,
        "activation must replace exactly one whole generation"
    );
    for sub in &mut subscribers {
        assert!(matches!(sub.poll().unwrap(), Delivery::Resync(s) if Arc::ptr_eq(&s, &active)));
    }
    assert_eq!(runtime.pending_alerts(8).unwrap(), previous_alerts);
    assert_eq!(runtime.ingest_observed(up, detect(up) + 1).unwrap(), 0);
    assert!(Arc::ptr_eq(&runtime.snapshot().unwrap(), &active));
    assert_eq!(runtime.pending_alerts(8).unwrap(), previous_alerts);
    for sub in &mut subscribers {
        assert!(matches!(sub.poll().unwrap(), Delivery::Unchanged));
    }
    assert_eq!(runtime.ingest_observed(down, detect(down)).unwrap(), 1);
    let live = runtime.snapshot().unwrap();
    assert_eq!((live.seq, live.config_revision), (active.seq + 1, rev));
    for sub in &mut subscribers {
        assert!(matches!(sub.poll().unwrap(), Delivery::Next(s) if Arc::ptr_eq(&s, &live)));
        assert!(matches!(sub.poll().unwrap(), Delivery::Unchanged));
    }
    let pending = runtime.pending_alerts(8).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[..1], previous_alerts);
    let page = alerts::decode(&alerts::encode(&live, &pending).unwrap(), &live).unwrap();
    for (alert, event, seq, kind) in [
        (&page.alerts[0], up, before.seq, "EMA21_UP"),
        (&page.alerts[1], down, live.seq, "EMA21_DOWN"),
    ] {
        assert_eq!(
            (
                alert.cursor,
                alert.instrument.as_str(),
                alert.date.as_str(),
                alert.kind.as_str(),
                alert.detected_at
            ),
            (
                seq,
                left.binding.instrument.as_str(),
                event.bar.date.as_str(),
                kind,
                detect(event)
            )
        );
    }
    drop(runtime);
    let canonical = encode(&live).unwrap();
    {
        let other = open(&db, &right);
        let current = other.snapshot().unwrap();
        assert_eq!(current, right_before);
        let mut subscriber = other.subscribe().unwrap();
        assert!(
            matches!(subscriber.poll().unwrap(), Delivery::Resync(s) if Arc::ptr_eq(&s, &current))
        );
        assert!(other.pending_alerts(8).unwrap().is_empty());
    }
    {
        let mut reopened = open(&db, &left);
        assert!(matches!(
            reopened.configure(before.config_revision, SEED.to_vec(), live.available_at + 1),
            Err(Error::Invalid("stale activation"))
        ));
        assert_eq!(encode(&reopened.snapshot().unwrap()).unwrap(), canonical);
        assert_eq!(reopened.pending_alerts(8).unwrap(), pending);
    }

    // Replay the real events without copying checkpoints. Stop after activation,
    // then make the live tail durable before attempting a stale projection commit.
    let source = SqliteJournal::open(&db).unwrap();
    let replay_db = dir.0.join("replay.sqlite");
    let copy = SqliteJournal::open(&replay_db).unwrap();
    let mut entries = Vec::new();
    source
        .read_events_into(STREAM, 0, input.len() + 1, &mut entries)
        .unwrap();
    assert_eq!(entries.len(), input.len() + 1);
    let (prefix, tail) = entries.split_at(entries.len() - 1);
    copy.append_events(STREAM, prefix).unwrap();
    {
        let staged = Runtime::open(copy, left.clone()).unwrap();
        assert_eq!(staged.snapshot().unwrap(), active);
        assert_eq!(
            staged.historical(before.seq).unwrap().as_ref(),
            Some(before.as_ref())
        );
        assert_eq!(staged.pending_alerts(8).unwrap(), previous_alerts);
    }
    let copy = SqliteJournal::open(&replay_db).unwrap();
    copy.append_events(STREAM, tail).unwrap();
    let key = ProjectionKey {
        namespace: format!("daily-alerts.v1:{STREAM}"),
        consumer_id: "daily.v1".into(),
        config_generation: left.revision,
        stream: STREAM.into(),
    };
    let final_checkpoint = source.checkpoint(&key, None).unwrap().unwrap();
    assert_eq!(final_checkpoint.applied_cursor, live.seq);
    let stale = before.seq;
    assert_eq!(
        copy.commit(&key, stale, &final_checkpoint, &pending),
        Err(JournalError::CursorConflict {
            expected: stale,
            actual: active.seq
        })
    );
    assert_eq!(
        copy.checkpoint(&key, None).unwrap().unwrap().applied_cursor,
        active.seq
    );
    assert_eq!(
        copy.pending_outbox(&key.namespace, 8).unwrap(),
        previous_alerts
    );
    let replayed = Runtime::open(copy, left).unwrap();
    assert_eq!(encode(&replayed.snapshot().unwrap()).unwrap(), canonical);
    assert_eq!(replayed.pending_alerts(8).unwrap(), pending);
}

#[test]
fn owner_budget_rejects_activation_and_rollback_before_journaling_but_not_recovery() {
    let dir = TestDir::new();
    // A restart may compact the history vectors to their length. This limit
    // still excludes the full history, without relying on Vec's growth factor.
    let tight = profile(16 * 1024);
    let roomy = profile(64 * 1024);
    let input: Vec<_> = fixture::daily(1, HISTORY + 1)
        .into_iter()
        .enumerate()
        .map(|(i, timed)| ClosedBar {
            bar: timed.bar,
            revision: 1,
            available_at: 1_704_153_600 + i as i64 * 86_400,
        })
        .collect();
    let at = input[HISTORY].available_at;

    // Same budgets and actual plans: the pair fits when little history is held.
    {
        let mut shallow = open(&dir.0.join("shallow.sqlite"), &tight);
        assert_eq!(shallow.ingest(&input[..1]).unwrap(), 1);
        assert_eq!(shallow.configure(1, ACTIVE.to_vec(), at).unwrap(), 2);
    }

    let db = dir.0.join("owner.sqlite");
    let durable_cursor = || SqliteJournal::open(&db).unwrap().cursor(STREAM).unwrap();
    let reject_activation = |runtime: &mut Runtime<SqliteJournal>| {
        let before = runtime.snapshot().unwrap();
        let error = runtime.configure(1, ACTIVE.to_vec(), at).unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Computation(reason) if reason.contains("budget")
            ),
            "{error}"
        );
        assert!(Arc::ptr_eq(&runtime.snapshot().unwrap(), &before));
        before
    };
    let before = {
        let mut runtime = open(&db, &tight);
        for batch in input[..HISTORY].chunks(BATCH) {
            assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
        }
        reject_activation(&mut runtime)
    };
    // SQLite permits only one owner; inspect the durable tail between owners.
    assert_eq!(durable_cursor(), before.seq);

    let continued = {
        let mut runtime = open(&db, &tight);
        assert_eq!(reject_activation(&mut runtime), before);
        assert_eq!(runtime.ingest(&input[HISTORY..]).unwrap(), 1);
        let after = runtime.snapshot().unwrap();
        assert_eq!((after.seq, after.config_revision), (before.seq + 1, 1));
        assert_eq!(after.as_of, input[HISTORY].bar.date);
        assert_eq!(after.ema[4].0, 200);
        assert!((after.ema[4].1.unwrap() - reference_ema(&input, 200)).abs() < 1e-8);
        after
    };
    assert_eq!(durable_cursor(), continued.seq);
    assert_eq!(open(&db, &tight).snapshot().unwrap(), continued);

    let active = {
        let mut runtime = open(&db, &roomy);
        let current = runtime.snapshot().unwrap();
        let readers: Vec<_> = (0..512).map(|_| runtime.snapshot().unwrap()).collect();
        assert!(readers.iter().all(|reader| Arc::ptr_eq(&current, reader)));
        assert_eq!(runtime.configure(1, ACTIVE.to_vec(), at + 1).unwrap(), 2);
        let active = runtime.snapshot().unwrap();
        assert_eq!((active.seq, active.config_revision), (continued.seq + 1, 2));
        assert_eq!(active.ema[4].0, 233);
        assert!((active.ema[4].1.unwrap() - reference_ema(&input, 233)).abs() < 1e-8);
        assert_eq!(*readers[0], *continued);
        active
    };
    assert_eq!(durable_cursor(), active.seq);

    // Replay a durable activation even under the tighter budget. Only the next
    // requested owner mutation (rollback) is refused by the aggregate check.
    {
        let mut runtime = open(&db, &tight);
        let current = runtime.snapshot().unwrap();
        assert_eq!(current, active);
        let error = runtime.rollback(2, at + 2).unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Computation(reason) if reason.contains("budget")
            ),
            "{error}"
        );
        assert!(Arc::ptr_eq(&runtime.snapshot().unwrap(), &current));
    }
    assert_eq!(durable_cursor(), active.seq);
    let mut runtime = open(&db, &roomy);
    assert_eq!(runtime.rollback(2, at + 2).unwrap(), 3);
    assert_eq!(runtime.snapshot().unwrap().ema, continued.ema);
    drop(runtime);
    assert_eq!(durable_cursor(), active.seq + 1);
}
