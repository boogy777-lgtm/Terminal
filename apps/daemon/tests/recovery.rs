use std::path::Path;
use terminal_application::{
    fixture,
    journal::RecoveryJournal,
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality, Snapshot},
    Ema,
};
use terminal_domain::multiscale::TimedBar;
use terminal_runtime::analyze_reviewed_v1;
use terminal_runtime::{ClosedBar, Error, Profile, Runtime, BATCH};
use terminal_storage::{memory::MemoryJournal, SqliteJournal};

const DAY: i64 = 86_400;
// The first synthetic candle becomes available at the start of Jan 2, 2024.
const EPOCH: i64 = 1_704_153_600;

fn profile() -> Profile {
    let mut resolved =
        terminal_config::resolve_json(include_str!("../../../instances/default.json")).unwrap();
    assert_eq!(resolved.len(), 1);
    let instance = resolved.remove(0);
    let timeframe = instance.frames.iter().find(|frame| *frame == "d1").unwrap();
    Profile {
        binding: Binding {
            namespace: "test.recovery".into(),
            instance: instance.id.clone(),
            instrument: instance.instrument.clone(),
            series: format!(
                "fixture:{}:close:unadjusted",
                instance.series_ref().unwrap()
            ),
            timeframe: timeframe.clone(),
        },
        revision: instance.revision,
        periods: instance.periods,
        quality: Quality::Historical,
        budget: 64 * 1024 * 1024,
    }
}

fn file_runtime(path: &Path, profile: &Profile) -> Runtime<SqliteJournal> {
    Runtime::open(SqliteJournal::open(path).unwrap(), profile.clone()).unwrap()
}

fn event(bars: &[TimedBar], index: usize) -> ClosedBar {
    ClosedBar {
        bar: bars[index].bar.clone(),
        revision: 1,
        available_at: EPOCH + index as i64 * DAY,
    }
}

fn ingest_all(runtime: &mut Runtime<impl RecoveryJournal>, events: &[ClosedBar]) {
    for batch in events.chunks(BATCH) {
        assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
    }
}

#[test]
fn repeated_unversioned_history_only_advances_changed_dates() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("journal.sqlite");
    let profile = profile();
    let mut bars = fixture::daily(2, 60);
    let mut input: Vec<_> = bars.iter().map(|b| b.bar.clone()).collect();
    let mut runtime = file_runtime(&database, &profile);
    let received_at = EPOCH + 60 * DAY;
    assert_eq!(runtime.reconcile(&input, received_at).unwrap(), 60);
    let original = runtime.snapshot().unwrap();
    assert_eq!(runtime.reconcile(&input, received_at + 1).unwrap(), 0);
    input[47].close += 400;
    bars[47].bar = input[47].clone();
    assert_eq!(runtime.reconcile(&input, received_at + 2).unwrap(), 1);
    drop(runtime);
    let mut reopened = file_runtime(&database, &profile);
    assert_eq!(reopened.reconcile(&input, received_at + 3).unwrap(), 0);
    let latest = reopened.snapshot().unwrap();
    assert_eq!(latest.seq, original.seq + 1);
    assert_eq!(latest.available_at, received_at + 2);
    assert_matches_client(&latest, &bars, &profile.periods);
    assert_eq!(
        reopened.historical(original.seq).unwrap().as_ref(),
        Some(original.as_ref())
    );
}

fn assert_matches_client(snapshot: &Snapshot, bars: &[TimedBar], periods: &[i32]) {
    let reviewed = analyze_reviewed_v1("d1", bars, periods).unwrap();
    assert_eq!(reviewed.len(), 1);
    assert_eq!(reviewed[0].series.timeframe, snapshot.binding.timeframe);
    assert_eq!(reviewed[0].series.points.len(), bars.len());
    let point = reviewed[0].series.points.last().unwrap();
    assert_eq!(snapshot.as_of, point.bar.bar.date);
    assert_eq!(snapshot.close, point.bar.bar.close);
    let expected: Vec<_> = periods
        .iter()
        .copied()
        .zip(point.ema.iter().copied())
        .collect();
    assert_eq!(
        snapshot.ema, expected,
        "client parity at {}",
        snapshot.as_of
    );
    assert!(snapshot.ema.iter().any(|(_, ema)| ema.is_some()));
}

fn assert_full_history_ema(snapshot: &Snapshot, bars: &[TimedBar], periods: &[i32]) {
    let expected: Vec<_> = periods
        .iter()
        .map(|&period| {
            let mut ema = Ema::new(period as usize);
            let value = bars.iter().fold(None, |_, bar| ema.update(bar.bar.close));
            (period, value)
        })
        .collect();
    assert_eq!(snapshot.ema, expected);
}

#[test]
fn sqlite_live_full_seed_matches_reopen_correction_activation_and_continuation() {
    let direct_dir = tempfile::tempdir().unwrap();
    let reopened_dir = tempfile::tempdir().unwrap();
    let profile = profile();
    let bars = fixture::daily(97, 86);
    let checkpoint = 80;
    let mut known = Vec::new();
    let mut direct = file_runtime(&direct_dir.path().join("journal.sqlite"), &profile);
    let mut restarted = file_runtime(&reopened_dir.path().join("journal.sqlite"), &profile);

    for index in 0..checkpoint {
        let input = event(&bars, index);
        for runtime in [&mut direct, &mut restarted] {
            assert_eq!(
                runtime
                    .ingest_observed(&input, input.available_at * 1000)
                    .unwrap(),
                1
            );
        }
        known.push(bars[index].clone());
        let published = direct.snapshot().unwrap();
        assert_eq!(published, restarted.snapshot().unwrap());
        assert_eq!(published.available_at, input.available_at);
        assert_full_history_ema(&published, &known, &profile.periods);
    }

    let original = restarted.snapshot().unwrap();
    assert!(original.ema.iter().any(|(_, value)| value.is_some()));
    assert!(original.ema.iter().any(|(_, value)| value.is_none()));
    drop(restarted);
    let mut restarted = file_runtime(&reopened_dir.path().join("journal.sqlite"), &profile);
    assert_eq!(restarted.snapshot().unwrap(), original);

    let mut correction = event(&bars, 35);
    correction.revision = 2;
    correction.bar.close += 30_000;
    correction.bar.high = correction.bar.high.max(correction.bar.close);
    correction.available_at = original.available_at + 1;
    known[35].bar = correction.bar.clone();
    for runtime in [&mut direct, &mut restarted] {
        assert_eq!(
            runtime.ingest(std::slice::from_ref(&correction)).unwrap(),
            1
        );
    }
    let corrected = direct.snapshot().unwrap();
    assert_eq!(corrected, restarted.snapshot().unwrap());
    assert_eq!(corrected.available_at, correction.available_at);
    assert_full_history_ema(&corrected, &known, &profile.periods);
    assert_ne!(corrected.ema, original.ema);
    for runtime in [&mut direct, &mut restarted] {
        assert_eq!(
            runtime.ingest(std::slice::from_ref(&correction)).unwrap(),
            0
        );
        assert_eq!(runtime.snapshot().unwrap(), corrected);
    }

    let periods = vec![7, 21, 50, 100];
    let activation_time = correction.available_at + 1;
    for runtime in [&mut direct, &mut restarted] {
        assert_eq!(
            runtime
                .configure(profile.revision, periods.clone(), activation_time)
                .unwrap(),
            profile.revision + 1
        );
    }
    let activated = direct.snapshot().unwrap();
    assert_eq!(activated, restarted.snapshot().unwrap());
    assert_eq!(activated.available_at, activation_time);
    assert_eq!(activated.ema.last(), Some(&(100, None)));
    assert_full_history_ema(&activated, &known, &periods);

    let mut truncated = Ema::new(21);
    let slice_value = known[known.len() - 21..]
        .iter()
        .fold(None, |_, bar| truncated.update(bar.bar.close));
    assert_ne!(
        slice_value, activated.ema[1].1,
        "last N closes cannot reconstruct a recursive EMA"
    );

    for index in checkpoint..bars.len() {
        let input = event(&bars, index);
        for runtime in [&mut direct, &mut restarted] {
            assert_eq!(
                runtime
                    .ingest_observed(&input, input.available_at * 1000)
                    .unwrap(),
                1
            );
        }
        known.push(bars[index].clone());
        let published = direct.snapshot().unwrap();
        assert_eq!(published, restarted.snapshot().unwrap());
        assert_eq!(published.available_at, input.available_at);
        assert_full_history_ema(&published, &known, &periods);
        for runtime in [&mut direct, &mut restarted] {
            assert_eq!(
                runtime
                    .ingest_observed(&input, input.available_at * 1000 + 1)
                    .unwrap(),
                0
            );
            assert_eq!(runtime.snapshot().unwrap(), published);
        }
    }
    assert_eq!(
        restarted.historical(original.seq).unwrap().as_ref(),
        Some(original.as_ref())
    );
    assert_full_history_ema(&original, &bars[..checkpoint], &profile.periods);
}

#[test]
fn rejected_activation_keeps_live_state_and_rollback_after_reopen_replays_to_current_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("journal.sqlite");
    let profile = profile();
    let bars = fixture::daily(41, 214);
    let mut runtime = file_runtime(&database, &profile);
    let first = bars.len() - 2;
    let events: Vec<_> = (0..bars.len()).map(|index| event(&bars, index)).collect();
    ingest_all(&mut runtime, &events[..first]);
    let original = runtime.snapshot().unwrap();
    let revision = profile.revision;
    let activation_time = original.available_at + 1;
    let mut subscription = runtime.subscribe().unwrap();
    assert!(matches!(subscription.poll().unwrap(), Delivery::Resync(s) if s == original));
    assert_matches_client(&original, &bars[..first], &profile.periods);
    assert!(original.ema.iter().all(|(_, ema)| ema.is_some()));

    assert!(runtime.rollback(revision, activation_time).is_err());
    assert!(runtime
        .configure(revision, vec![21, 21], activation_time)
        .is_err());
    assert!(runtime
        .configure(revision + 1, vec![7, 21], activation_time)
        .is_err());
    assert!(runtime
        .configure(revision, vec![7, 21], original.available_at - 1)
        .is_err());
    assert_eq!(
        runtime
            .configure(revision, profile.periods.clone(), activation_time)
            .unwrap(),
        revision,
        "identical candidate must not create a generation"
    );
    assert_eq!(runtime.revision(), revision);
    assert_eq!(runtime.snapshot().unwrap(), original);
    assert!(matches!(
        runtime.historical(original.seq + 1),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(subscription.poll().unwrap(), Delivery::Unchanged));

    let new_periods = vec![7, 21, 50, 233];
    let activated_revision = runtime
        .configure(revision, new_periods.clone(), activation_time)
        .unwrap();
    assert_eq!(activated_revision, revision + 1);
    let activated = runtime.snapshot().unwrap();
    assert_eq!(activated.seq, original.seq + 1);
    assert_eq!(activated.config_revision, activated_revision);
    assert_eq!(activated.available_at, activation_time);
    assert_eq!(activated.as_of, original.as_of);
    assert_eq!(activated.ema.last(), Some(&(233, None)));
    assert_matches_client(&activated, &bars[..first], &new_periods);
    assert!(matches!(subscription.poll().unwrap(), Delivery::Resync(s) if s == activated));
    drop(runtime);

    let mut runtime = file_runtime(&database, &profile);
    assert_eq!(runtime.snapshot().unwrap(), activated);
    assert_eq!(
        runtime.historical(original.seq).unwrap().as_ref(),
        Some(original.as_ref())
    );
    ingest_all(&mut runtime, &events[first..]);
    let ahead = runtime.snapshot().unwrap();
    assert_matches_client(&ahead, &bars, &new_periods);
    assert!(runtime.rollback(revision, ahead.available_at + 1).is_err());
    assert!(runtime
        .rollback(activated_revision, ahead.available_at - 1)
        .is_err());
    assert_eq!(runtime.snapshot().unwrap(), ahead);
    assert!(matches!(
        runtime.historical(ahead.seq + 1),
        Err(Error::Invalid(_))
    ));

    let rollback_time = ahead.available_at + 1;
    let restored_revision = runtime.rollback(activated_revision, rollback_time).unwrap();
    assert_eq!(restored_revision, activated_revision + 1);
    let restored = runtime.snapshot().unwrap();
    assert_eq!(restored.seq, ahead.seq + 1);
    assert_eq!(restored.config_revision, restored_revision);
    assert_eq!(restored.available_at, rollback_time);
    assert_eq!(restored.as_of, ahead.as_of);
    assert_matches_client(&restored, &bars, &profile.periods);
    assert_ne!(
        restored.ema, original.ema,
        "rollback must include post-activation candles"
    );
    drop(runtime);

    let runtime = file_runtime(&database, &profile);
    assert_eq!(runtime.snapshot().unwrap(), restored);
    assert_eq!(runtime.revision(), restored_revision);
    for expected in [original, activated, ahead, restored] {
        assert_eq!(
            runtime.historical(expected.seq).unwrap().as_ref(),
            Some(expected.as_ref())
        );
    }
}

#[test]
fn late_insert_and_correction_keep_old_views_and_match_memory_sqlite_and_client() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("journal.sqlite");
    let profile = profile();
    let bars = fixture::daily(29, 213);
    let missing = 139;
    let arrivals: Vec<_> = (0..bars.len())
        .filter(|&index| index != missing)
        .map(|index| event(&bars, index))
        .collect();
    // One whole 24-hour candle is absent; the known arrivals straddle it.
    assert_eq!(
        arrivals[missing].available_at - arrivals[missing - 1].available_at,
        2 * DAY
    );
    let mut known = bars.clone();
    let omitted = known.remove(missing);

    let mut memory = Runtime::open(MemoryJournal::default(), profile.clone()).unwrap();
    let mut sqlite = file_runtime(&database, &profile);
    ingest_all(&mut memory, &arrivals);
    ingest_all(&mut sqlite, &arrivals);
    assert_eq!(memory.bar_count(), bars.len() - 1);
    assert_eq!(sqlite.bar_count(), bars.len() - 1);
    let before_insert = memory.snapshot().unwrap();
    assert_eq!(sqlite.snapshot().unwrap(), before_insert);
    assert_matches_client(&before_insert, &known, &profile.periods);

    let late = ClosedBar {
        bar: omitted.bar,
        revision: 1,
        available_at: before_insert.available_at + DAY,
    };
    assert_eq!(memory.ingest(std::slice::from_ref(&late)).unwrap(), 1);
    assert_eq!(sqlite.ingest(std::slice::from_ref(&late)).unwrap(), 1);
    let after_insert = memory.snapshot().unwrap();
    assert_eq!(after_insert.seq, before_insert.seq + 1);
    assert_eq!(after_insert.available_at, late.available_at);
    assert_eq!(after_insert.as_of, before_insert.as_of);
    assert_ne!(after_insert.ema, before_insert.ema);
    assert_matches_client(&after_insert, &bars, &profile.periods);
    assert_eq!(sqlite.snapshot().unwrap(), after_insert);
    drop(sqlite);
    let mut sqlite = file_runtime(&database, &profile);
    assert_eq!(sqlite.snapshot().unwrap(), after_insert);

    // Right after reopen the same logical event is still a no-op, even if its
    // arrival is repeated at a later clock time.
    let mut duplicate = late.clone();
    duplicate.available_at += DAY;
    assert_eq!(memory.ingest(std::slice::from_ref(&duplicate)).unwrap(), 0);
    assert_eq!(sqlite.ingest(&[duplicate]).unwrap(), 0);
    assert_eq!(sqlite.snapshot().unwrap(), after_insert);

    let corrected_index = bars.len() - 12;
    let mut corrected_bars = bars.clone();
    let bar = &mut corrected_bars[corrected_index].bar;
    bar.close += 30_000;
    bar.high = bar.high.max(bar.close);
    let mut correction = ClosedBar {
        bar: bar.clone(),
        revision: 1,
        available_at: after_insert.available_at + DAY,
    };
    assert!(matches!(
        memory.ingest(std::slice::from_ref(&correction)),
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        sqlite.ingest(std::slice::from_ref(&correction)),
        Err(Error::Conflict(_))
    ));
    assert_eq!(sqlite.snapshot().unwrap(), after_insert);
    correction.revision += 1;
    assert_eq!(memory.ingest(std::slice::from_ref(&correction)).unwrap(), 1);
    assert_eq!(sqlite.ingest(std::slice::from_ref(&correction)).unwrap(), 1);
    let corrected = memory.snapshot().unwrap();
    assert_eq!(corrected.seq, after_insert.seq + 1);
    assert_eq!(corrected.available_at, correction.available_at);
    assert_eq!(corrected.as_of, after_insert.as_of);
    assert_eq!(corrected.close, after_insert.close);
    assert_ne!(corrected.ema, after_insert.ema);
    assert_matches_client(&corrected, &corrected_bars, &profile.periods);
    assert_eq!(sqlite.snapshot().unwrap(), corrected);
    drop(sqlite);

    let sqlite = file_runtime(&database, &profile);
    assert_eq!(sqlite.bar_count(), bars.len());
    assert_eq!(sqlite.snapshot().unwrap(), corrected);
    assert!(memory.historical(0).unwrap().is_none());
    assert!(sqlite.historical(0).unwrap().is_none());
    for (expected, known_to_cursor) in [
        (before_insert, known.as_slice()),
        (after_insert, bars.as_slice()),
        (corrected, corrected_bars.as_slice()),
    ] {
        let replayed = sqlite.historical(expected.seq).unwrap().unwrap();
        assert_eq!(&replayed, expected.as_ref());
        assert_eq!(
            memory.historical(expected.seq).unwrap(),
            Some(replayed.clone())
        );
        assert_matches_client(&replayed, known_to_cursor, &profile.periods);
    }
    let end = memory.snapshot().unwrap().seq;
    assert!(matches!(memory.historical(end + 1), Err(Error::Invalid(_))));
    assert!(matches!(sqlite.historical(end + 1), Err(Error::Invalid(_))));
}

#[test]
fn malformed_batch_has_no_durable_prefix_and_the_valid_event_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("journal.sqlite");
    let profile = profile();
    let bars = fixture::daily(7, 3);
    let mut runtime = file_runtime(&database, &profile);
    assert_eq!(runtime.ingest(&[event(&bars, 0)]).unwrap(), 1);
    let before = runtime.snapshot().unwrap();
    let candidate = event(&bars, 1);
    let mut malformed = event(&bars, 2);
    malformed.bar.volume = -1;
    assert!(runtime.ingest(&[candidate.clone(), malformed]).is_err());
    let mut backwards = event(&bars, 2);
    backwards.available_at = candidate.available_at - 1;
    assert!(matches!(
        runtime.ingest(&[candidate.clone(), backwards]),
        Err(Error::Invalid(_))
    ));
    assert_eq!(runtime.bar_count(), 1);
    assert_eq!(runtime.snapshot().unwrap(), before);
    assert!(matches!(
        runtime.historical(before.seq + 1),
        Err(Error::Invalid(_))
    ));
    drop(runtime);

    let mut runtime = file_runtime(&database, &profile);
    assert_eq!(runtime.snapshot().unwrap(), before);
    assert_eq!(runtime.bar_count(), 1);
    assert_eq!(runtime.ingest(&[candidate.clone(), candidate]).unwrap(), 1);
    assert_eq!(runtime.bar_count(), 2);
    assert_eq!(runtime.snapshot().unwrap().seq, before.seq + 1);
}

#[test]
fn subscription_resyncs_after_a_sequence_gap_then_resumes_contiguous_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("journal.sqlite");
    let profile = profile();
    // One committed bar, BATCH + 1 distinct rejected (then retried) inputs, one final bar.
    let bars = fixture::daily(17, BATCH + 3);
    let inputs: Vec<_> = (0..bars.len()).map(|index| event(&bars, index)).collect();
    let resync_at = inputs.len() - 1;
    let rejected = &inputs[1..resync_at];
    assert_eq!(rejected.len(), BATCH + 1);

    let mut reference = Runtime::open(MemoryJournal::default(), profile.clone()).unwrap();
    ingest_all(&mut reference, &inputs);
    let first = reference.historical(1).unwrap().unwrap();
    let resync = reference.historical(resync_at as u64).unwrap().unwrap();
    let expected = reference.snapshot().unwrap();

    {
        let mut runtime = file_runtime(&database, &profile);
        let mut subscription = runtime.subscribe().unwrap();
        assert!(matches!(subscription.poll().unwrap(), Delivery::Unchanged));
        assert_eq!(runtime.ingest(&inputs[..1]).unwrap(), 1);
        assert!(
            matches!(subscription.poll().unwrap(), Delivery::Resync(s) if s.as_ref() == &first)
        );
        assert!(matches!(
            runtime.ingest(rejected),
            Err(Error::Capacity("input batch"))
        ));
        assert_eq!(runtime.snapshot().as_deref(), Some(&first));
        assert!(matches!(subscription.poll().unwrap(), Delivery::Unchanged));
    }

    // A durable partial append would be applied during open and change this cursor.
    let mut runtime = file_runtime(&database, &profile);
    assert_eq!(runtime.bar_count(), 1);
    assert_eq!(runtime.snapshot().as_deref(), Some(&first));
    let mut subscription = runtime.subscribe().unwrap();
    assert!(matches!(subscription.poll().unwrap(), Delivery::Resync(s) if s.as_ref() == &first));

    ingest_all(&mut runtime, rejected);
    assert!(matches!(subscription.poll().unwrap(), Delivery::Resync(s) if s.as_ref() == &resync));
    assert!(matches!(subscription.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.ingest(&inputs[resync_at..]).unwrap(), 1);
    assert!(matches!(subscription.poll().unwrap(), Delivery::Next(s) if s == expected));
    assert_eq!(runtime.bar_count(), inputs.len());
    assert_matches_client(&expected, &bars, &profile.periods);

    for (i, bar) in bars.iter().enumerate() {
        let seq = i as u64 + 1;
        let actual = runtime.historical(seq).unwrap().unwrap();
        assert_eq!((actual.seq, actual.close), (seq, bar.bar.close));
        assert_eq!(
            Some(actual),
            reference.historical(seq).unwrap(),
            "reference mismatch at cursor {seq}"
        );
    }

    let published = runtime.snapshot().unwrap();
    for page in inputs.chunks(BATCH) {
        assert_eq!(runtime.ingest(page).unwrap(), 0);
    }
    assert!(std::sync::Arc::ptr_eq(
        &runtime.snapshot().unwrap(),
        &published
    ));
    assert!(matches!(subscription.poll().unwrap(), Delivery::Unchanged));
    assert!(runtime.pending_alerts(1).unwrap().is_empty());
    drop(runtime);
    assert_eq!(file_runtime(&database, &profile).snapshot(), Some(expected));
}

#[test]
fn retaining_a_read_adapter_does_not_keep_an_orphaned_publication_live() {
    let mut runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    runtime.ingest(&[event(&fixture::daily(2, 1), 0)]).unwrap();
    let reader = runtime.reader();
    let retained = reader.snapshot().unwrap();
    let mut subscription = runtime.subscribe().unwrap();
    drop(runtime);
    assert!(reader.snapshot().is_none());
    assert!(matches!(subscription.poll(), Err(Error::Closed)));
    assert_eq!(retained.seq, 1);
}

#[test]
fn subscription_capacity_is_bounded_and_stop_or_drop_releases_one_slot() {
    const LIMIT: usize = 64;
    let runtime = Runtime::open(MemoryJournal::default(), profile()).unwrap();
    let mut subscribers: Vec<_> = (0..LIMIT).map(|_| runtime.subscribe().unwrap()).collect();
    assert!(matches!(runtime.subscribe(), Err(Error::Capacity(_))));
    subscribers[0].stop();
    subscribers[0].stop();
    assert!(matches!(subscribers[0].poll(), Err(Error::Closed)));
    let replacement = runtime.subscribe().unwrap();
    assert!(matches!(runtime.subscribe(), Err(Error::Capacity(_))));
    drop(subscribers.pop().unwrap());
    let mut final_slot = runtime.subscribe().unwrap();
    assert!(matches!(runtime.subscribe(), Err(Error::Capacity(_))));
    drop(replacement);
    drop(runtime);
    assert!(matches!(final_slot.poll(), Err(Error::Closed)));
}
