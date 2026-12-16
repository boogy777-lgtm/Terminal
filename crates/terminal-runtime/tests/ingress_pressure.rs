//! Daily ingress under deterministic rejection by the real in-memory journal.
#[path = "../src/journal_fixture.rs"]
mod journal_fixture;
#[path = "../../../TESTS/support/pressure_journal.rs"]
pub mod pressure_journal;

use pressure_journal::{Fault, Operation, PressureJournal, Reads};
use terminal_application::{
    fixture,
    journal::{Journal, JournalError, RecoveryJournal},
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Delivery},
};
use terminal_domain::multiscale::MAX_INPUT_BARS;
use terminal_runtime::{ClosedBar, Error, Profile, Runtime, BATCH};

use journal_fixture::{close, profile};

fn commit_queue_full(error: Error) {
    assert!(
        matches!(error, Error::Storage(ref message)
        if message == &JournalError::QueueFull.to_string()),
        "{error:?}"
    );
}

fn equivalent(
    actual: &Runtime<PressureJournal>,
    actual_journal: &PressureJournal,
    expected: &Runtime<PressureJournal>,
    expected_journal: &PressureJournal,
    cursor: u64,
) {
    assert_eq!(actual.snapshot(), expected.snapshot());
    assert_eq!(actual.bar_count(), expected.bar_count());
    assert_eq!(actual.revision(), expected.revision());
    assert_eq!(
        actual.pending_alerts(100).unwrap(),
        expected.pending_alerts(100).unwrap()
    );
    assert_eq!(
        actual.recovery_report(0, 100).unwrap(),
        expected.recovery_report(0, 100).unwrap()
    );
    let stream = actual_journal.stream();
    assert_eq!(stream, expected_journal.stream());
    assert_eq!(actual_journal.cursor(&stream).unwrap(), cursor);
    assert_eq!(expected_journal.cursor(&stream).unwrap(), cursor);
    assert_eq!(
        actual_journal.read(&stream, 0, 100).unwrap(),
        expected_journal.read(&stream, 0, 100).unwrap()
    );
    let key = actual_journal.key();
    assert_eq!(key, expected_journal.key());
    let actual_checkpoint = actual_journal.checkpoint(&key, None).unwrap().unwrap();
    let expected_checkpoint = expected_journal.checkpoint(&key, None).unwrap().unwrap();
    assert_eq!(actual_checkpoint.applied_cursor, cursor);
    assert_eq!(actual_checkpoint, expected_checkpoint);
}

#[test]
fn rejected_first_append_is_retained_by_caller_and_retry_publishes() {
    let journal = PressureJournal::default();
    let control = PressureJournal::default();
    let mut actual = Runtime::open(journal.clone(), profile()).unwrap();
    let mut expected = Runtime::open(control.clone(), profile()).unwrap();
    let mut subscriber = actual.subscribe().unwrap();
    let first = close(0);

    journal.reject_next(Operation::Append, Fault::QueueFull);
    assert!(matches!(
        actual.ingest(std::slice::from_ref(&first)),
        Err(Error::Backpressure)
    ));
    assert_eq!(journal.cursor(&journal.stream()).unwrap(), 0);
    assert_eq!(actual.bar_count(), 0);
    assert!(actual.snapshot().is_none());
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(actual.ingest(std::slice::from_ref(&first)).unwrap(), 1);
    assert_eq!(expected.ingest(std::slice::from_ref(&first)).unwrap(), 1);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
    equivalent(&actual, &journal, &expected, &control, 1);

    // Missing two publications forces a resync rather than a misleading Next.
    for event in [close(1), close(2)] {
        actual.ingest(std::slice::from_ref(&event)).unwrap();
        expected.ingest(std::slice::from_ref(&event)).unwrap();
    }
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
    equivalent(&actual, &journal, &expected, &control, 3);
    drop(actual);
    let mut reopened = Runtime::open(journal.clone(), profile()).unwrap();
    assert_eq!(reopened.ingest(&[first]).unwrap(), 0);
    equivalent(&reopened, &journal, &expected, &control, 3);
}

#[test]
fn rejected_first_commit_replays_durable_input_on_reopen() {
    let journal = PressureJournal::default();
    let control = PressureJournal::default();
    let mut actual = Runtime::open(journal.clone(), profile()).unwrap();
    let mut expected = Runtime::open(control.clone(), profile()).unwrap();
    let mut subscriber = actual.subscribe().unwrap();
    let first = close(0);
    journal.reject_next(Operation::Commit, Fault::QueueFull);
    commit_queue_full(actual.ingest(std::slice::from_ref(&first)).unwrap_err());
    assert_eq!(journal.cursor(&journal.stream()).unwrap(), 1);
    assert_eq!(journal.checkpoint(&journal.key(), None).unwrap(), None);
    assert_eq!(actual.bar_count(), 0);
    assert!(actual.snapshot().is_none());
    journal.take_reads();
    assert_eq!(actual.historical(0).unwrap(), None);
    assert_eq!(journal.take_reads(), Reads::default());
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert!(matches!(
        actual.ingest(std::slice::from_ref(&first)),
        Err(Error::Closed)
    ));
    drop(actual);
    assert!(matches!(subscriber.poll(), Err(Error::Closed)));

    let mut reopened = Runtime::open(journal.clone(), profile()).unwrap();
    let mut resumed = reopened.subscribe().unwrap();
    assert!(matches!(resumed.poll().unwrap(), Delivery::Resync(_)));
    assert_eq!(reopened.ingest(std::slice::from_ref(&first)).unwrap(), 0);
    assert_eq!(expected.ingest(&[first]).unwrap(), 1);
    equivalent(&reopened, &journal, &expected, &control, 1);
}

#[test]
fn rejected_observed_crossing_preserves_outbox_and_cursors() {
    for operation in [Operation::Append, Operation::Commit] {
        let journal = PressureJournal::default();
        let control = PressureJournal::default();
        let mut settings = profile();
        settings.periods = vec![21];
        let mut actual = Runtime::open(journal.clone(), settings.clone()).unwrap();
        let mut expected = Runtime::open(control.clone(), settings.clone()).unwrap();
        let history: Vec<_> = (0..24).map(close).collect();
        actual.ingest(&history).unwrap();
        expected.ingest(&history).unwrap();
        let mut subscriber = actual.subscribe().unwrap();
        assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
        let before = actual.snapshot().unwrap();
        let checkpoint = journal.checkpoint(&journal.key(), None).unwrap();
        let mut crossing = close(24);
        crossing.bar.open = 1;
        crossing.bar.high = 1;
        crossing.bar.low = 1;
        crossing.bar.close = 1;
        let detected_at = 1_800_000_000_000;

        journal.reject_next(operation, Fault::QueueFull);
        let error = actual.ingest_observed(&crossing, detected_at).unwrap_err();
        if operation == Operation::Append {
            assert!(matches!(error, Error::Backpressure));
        } else {
            commit_queue_full(error);
        }
        assert_eq!(actual.snapshot().unwrap(), before);
        assert_eq!(actual.bar_count(), 24);
        assert_eq!(
            journal.checkpoint(&journal.key(), None).unwrap(),
            checkpoint
        );
        assert_eq!(
            journal.cursor(&journal.stream()).unwrap(),
            if operation == Operation::Append {
                24
            } else {
                25
            }
        );
        assert!(journal
            .pending_outbox(&journal.key().namespace, 100)
            .unwrap()
            .is_empty());
        assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
        if operation == Operation::Append {
            assert_eq!(actual.ingest_observed(&crossing, detected_at).unwrap(), 1);
            assert!(matches!(subscriber.poll().unwrap(), Delivery::Next(_)));
        } else {
            assert!(matches!(actual.recovery_report(0, 100), Err(Error::Closed)));
            drop(actual);
            actual = Runtime::open(journal.clone(), settings).unwrap();
            let mut resumed = actual.subscribe().unwrap();
            assert!(matches!(resumed.poll().unwrap(), Delivery::Resync(_)));
            assert_eq!(actual.ingest_observed(&crossing, detected_at).unwrap(), 0);
        }
        assert_eq!(expected.ingest_observed(&crossing, detected_at).unwrap(), 1);
        assert_eq!(expected.pending_alerts(100).unwrap().len(), 1);
        equivalent(&actual, &journal, &expected, &control, 25);
    }
}

fn daily(count: usize) -> Vec<ClosedBar> {
    fixture::daily(2, count)
        .into_iter()
        .enumerate()
        .map(|(index, row)| ClosedBar {
            bar: row.bar,
            revision: 1,
            available_at: index as i64 + 1,
        })
        .collect()
}

fn current_without_reads(runtime: &Runtime<PressureJournal>, journal: &PressureJournal) {
    let expected = runtime.snapshot().as_deref().cloned();
    let seq = expected.as_ref().map_or(0, |snapshot| snapshot.seq);
    journal.take_reads();
    assert_eq!(runtime.historical(seq).unwrap(), expected);
    assert_eq!(journal.take_reads(), Reads::default());
}

#[test]
fn current_snapshot_is_authoritative_across_correction_activation_and_reopen() {
    let journal = PressureJournal::default();
    let mut runtime = Runtime::open(journal.clone(), profile()).unwrap();
    current_without_reads(&runtime, &journal);
    let input = daily(300);
    for batch in input.chunks(BATCH) {
        assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
    }
    let original = runtime.snapshot().unwrap();
    let original_value = original.as_ref().clone();
    current_without_reads(&runtime, &journal);

    let mut correction = input[299].clone();
    correction.revision = 2;
    correction.available_at = 301;
    correction.bar.close += 1;
    correction.bar.high += 1;
    assert_eq!(runtime.ingest(&[correction.clone()]).unwrap(), 1);
    let corrected = runtime.snapshot().unwrap();
    let corrected_value = corrected.as_ref().clone();
    assert_eq!(original.as_ref(), &original_value);
    assert_eq!(corrected.as_ref(), &corrected_value);
    assert_ne!(original.ema, corrected.ema);
    current_without_reads(&runtime, &journal);
    assert_eq!(runtime.configure(1, vec![3], 302).unwrap(), 2);
    let activated = runtime.snapshot().unwrap();
    assert_eq!(activated.seq, 302);
    assert_eq!(activated.config_revision, 2);
    assert_eq!(original.as_ref(), &original_value);
    assert_eq!(corrected.as_ref(), &corrected_value);
    current_without_reads(&runtime, &journal);
    assert!(matches!(
        runtime.historical(303),
        Err(Error::Invalid("future cursor"))
    ));

    for (cursor, expected) in [(300, &original), (301, &corrected)] {
        journal.take_reads();
        assert_eq!(
            runtime.historical(cursor).unwrap().as_ref(),
            Some(expected.as_ref())
        );
        let reads = journal.take_reads();
        assert!(
            reads.pages.iter().filter(|(_, len)| *len > 0).count() >= 3,
            "{reads:?}"
        );
        assert!(
            reads
                .pages
                .iter()
                .all(|(limit, len)| *limit <= BATCH && *len <= *limit),
            "{reads:?}"
        );
    }
    assert_eq!(runtime.ingest(&[correction.clone()]).unwrap(), 0);
    assert_eq!(runtime.snapshot().unwrap(), activated);
    drop(runtime);
    let mut reopened = Runtime::open(journal.clone(), profile()).unwrap();
    current_without_reads(&reopened, &journal);
    assert_eq!(reopened.snapshot().unwrap(), activated);
    assert_eq!(
        reopened.historical(300).unwrap().as_ref(),
        Some(original.as_ref())
    );
    assert_eq!(
        reopened.historical(301).unwrap().as_ref(),
        Some(corrected.as_ref())
    );
    assert_eq!(reopened.ingest(&[correction]).unwrap(), 0);
}

#[test]
fn current_empty_snapshot_after_activation_needs_no_journal_reads() {
    let journal = PressureJournal::default();
    let mut runtime = Runtime::open(journal.clone(), profile()).unwrap();
    assert_eq!(runtime.configure(1, vec![3], 1).unwrap(), 2);
    assert!(runtime.snapshot().is_none());
    journal.take_reads();
    assert_eq!(runtime.historical(1).unwrap(), None);
    assert_eq!(journal.take_reads(), Reads::default());
    assert!(matches!(
        runtime.historical(2),
        Err(Error::Invalid("future cursor"))
    ));
}

#[test]
fn failed_commit_keeps_current_correction_or_activation_at_last_committed_snapshot() {
    for activation in [false, true] {
        let journal = PressureJournal::default();
        let control = PressureJournal::default();
        let mut runtime = Runtime::open(journal.clone(), profile()).unwrap();
        let mut expected = Runtime::open(control.clone(), profile()).unwrap();
        let input = daily(3);
        runtime.ingest(&input).unwrap();
        expected.ingest(&input).unwrap();
        let mut correction = input[0].clone();
        correction.revision = 2;
        correction.available_at = 4;
        correction.bar.high += 1;
        runtime.ingest(&[correction.clone()]).unwrap();
        expected.ingest(&[correction.clone()]).unwrap();
        runtime.configure(1, vec![3], 5).unwrap();
        expected.configure(1, vec![3], 5).unwrap();
        let pinned = runtime.snapshot().unwrap();
        let pinned_value = pinned.as_ref().clone();
        journal.reject_next(Operation::Commit, Fault::QueueFull);
        if activation {
            commit_queue_full(runtime.configure(2, vec![4], 6).unwrap_err());
            expected.configure(2, vec![4], 6).unwrap();
        } else {
            correction.revision = 3;
            correction.available_at = 6;
            correction.bar.high += 1;
            commit_queue_full(runtime.ingest(&[correction.clone()]).unwrap_err());
            expected.ingest(&[correction.clone()]).unwrap();
        }
        assert_eq!(runtime.snapshot().unwrap().as_ref(), &pinned_value);
        assert_eq!(pinned.as_ref(), &pinned_value);
        current_without_reads(&runtime, &journal);
        assert!(matches!(
            runtime.historical(pinned.seq + 1),
            Err(Error::Invalid("future cursor"))
        ));
        assert!(matches!(
            runtime.configure(2, vec![4], 6),
            Err(Error::Closed)
        ));
        assert!(matches!(runtime.ingest(&[correction]), Err(Error::Closed)));
        drop(runtime);
        let reopened = Runtime::open(journal.clone(), profile()).unwrap();
        assert_eq!(pinned.as_ref(), &pinned_value);
        current_without_reads(&reopened, &journal);
        equivalent(&reopened, &journal, &expected, &control, 6);
    }
}

#[test]
fn configuration_append_backpressure_is_distinct_from_other_storage_errors() {
    let journal = PressureJournal::default();
    let mut runtime = Runtime::open(journal.clone(), profile()).unwrap();
    runtime.ingest(&[close(0)]).unwrap();
    let before = runtime.snapshot().unwrap();
    journal.reject_next(Operation::Append, Fault::QueueFull);
    assert!(matches!(
        runtime.configure(1, vec![3], 2),
        Err(Error::Backpressure)
    ));
    assert_eq!(journal.cursor(&journal.stream()).unwrap(), 1);
    assert_eq!(runtime.snapshot().unwrap(), before);
    journal.reject_next(Operation::Append, Fault::Nack);
    assert!(
        matches!(runtime.configure(1, vec![3], 2), Err(Error::Storage(message))
        if message == JournalError::WorkerUnavailable.to_string())
    );
    assert_eq!(journal.cursor(&journal.stream()).unwrap(), 1);
    assert_eq!(runtime.configure(1, vec![3], 2).unwrap(), 2);
    assert_eq!(runtime.snapshot().unwrap().seq, 2);
}

#[test]
fn maximum_daily_history_is_accepted_but_an_extra_distinct_bar_is_not() {
    let journal = PressureJournal::default();
    let mut runtime = Runtime::open(journal.clone(), profile()).unwrap();
    let input = daily(MAX_INPUT_BARS);
    for batch in input.chunks(BATCH) {
        assert_eq!(runtime.ingest(batch).unwrap(), batch.len());
    }
    assert_eq!(runtime.bar_count(), MAX_INPUT_BARS);
    let pinned = runtime.snapshot().unwrap();
    assert_eq!(pinned.seq, MAX_INPUT_BARS as u64);
    current_without_reads(&runtime, &journal);
    assert_eq!(runtime.ingest(&[input[0].clone()]).unwrap(), 0);
    let mut extra = input[0].clone();
    extra.bar.date = "2023-12-31".into();
    extra.available_at = MAX_INPUT_BARS as i64 + 1;
    assert!(matches!(
        runtime.ingest(&[extra]),
        Err(Error::Capacity("history"))
    ));
    assert_eq!(
        journal.cursor(&journal.stream()).unwrap(),
        MAX_INPUT_BARS as u64
    );
    assert_eq!(runtime.snapshot().unwrap(), pinned);
    drop(runtime);
    let reopened = Runtime::open(journal.clone(), profile()).unwrap();
    assert_eq!(reopened.bar_count(), MAX_INPUT_BARS);
    assert_eq!(reopened.snapshot().unwrap(), pinned);
    current_without_reads(&reopened, &journal);
}
