#[path = "../../../../TESTS/support/pressure_journal.rs"]
pub mod pressure_journal;

use chrono::{DateTime, FixedOffset};
use pressure_journal::{Fault, Operation as JournalOperation, PressureJournal};
use std::num::{NonZeroU32, NonZeroU64};
use terminal_application::journal::{Checkpoint, Journal, JournalError, Record, RecoveryJournal};
use terminal_data::{
    coverage::*,
    identity::*,
    journal::{Acceptance, CandlePartition},
    provider::*,
    recovery::*,
};
use terminal_provider_moex::*;
use terminal_storage::SqliteJournal;

const CAPTURE: &str = include_str!("fixtures/sber-tqbr-daily.json");

fn label(value: &str) -> Label {
    Label::new(value).unwrap()
}

fn open<'a>(
    journal: &'a dyn RecoveryJournal,
    request: HistoryRequest,
    namespace: &str,
    normalization: u32,
    generation: u64,
) -> RecordedBackfill<'a> {
    RecordedBackfill::open(
        journal,
        request,
        &label(namespace),
        NonZeroU32::new(normalization).unwrap(),
        NonZeroU64::new(generation).unwrap(),
    )
    .unwrap()
}

struct Capture;

impl ReadTransport for Capture {
    fn get(&self, _: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        Ok(ReadResponse {
            status: 200,
            body: CAPTURE.into(),
            retry_after_seconds: None,
            received_at: DateTime::parse_from_rfc3339("2025-03-14T00:00:00+03:00")
                .unwrap()
                .timestamp(),
        })
    }
}

fn fixture() -> (HistoryRequest, HistoryPage) {
    let start = DateTime::parse_from_rfc3339("2025-03-10T00:00:00+03:00")
        .unwrap()
        .timestamp();
    let range = TimeRange::new(start, start + 3 * 86_400).unwrap();
    let scope = StreamScope {
        connection: label("free"),
        stream: label("candles"),
        epoch: 1,
        mapping_version: 3,
    };
    let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", "moex.iss").unwrap();
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: label("equity-moscow"),
        version: 1,
    });
    let request = HistoryRequest::new(
        series.clone(),
        scope.clone(),
        range,
        (0..3)
            .map(|day| TimeRange::new(start + day * 86_400, start + (day + 1) * 86_400).unwrap())
            .collect(),
    )
    .unwrap();
    let listing = HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: label("moex.iss"),
            instrument: series.shape.instrument.clone(),
            symbol: label("SBER"),
            version: 3,
            valid: range,
        },
        shape: series.shape,
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Unknown,
            storage: Entitlement::Unknown,
            freshness: Freshness::Delayed { seconds: 900 },
            available_range: Some(range),
            basis: label("fixture-profile"),
        },
        native: IssListing {
            engine: label("stock"),
            market: label("shares"),
            candle_interval: 24,
            market_offset: FixedOffset::east_opt(10_800).unwrap(),
        },
    };
    let adapter = Moex::new(
        Connection {
            id: scope.connection,
            endpoint_profile: label("iss-public"),
            credential_reference: None,
            quota_scope: None,
        },
        vec![listing],
        Capture,
        FinalityPolicy::CalendarElapsed {
            settlement_grace_seconds: 900,
        },
    )
    .unwrap();
    let page = adapter.get_history(&request, None).unwrap();
    assert_eq!(page.candles.len(), 3);
    (request, page)
}

fn pages(mut captured: HistoryPage) -> (HistoryPage, HistoryPage) {
    // The overlap is identical; only the second page supplies the last slot.
    for (index, candle) in captured.candles.iter_mut().enumerate() {
        candle.provenance.native_revision = Some(40 + index as u64);
        candle.provenance.observed_at += index as i64;
    }
    let mut first = captured.clone();
    first.candles.truncate(2);
    first.end = PageEnd::Next(label("2"));
    let mut second = captured;
    second.cursor = Some(label("2"));
    second.candles.remove(0);
    second.end = PageEnd::End(Terminator::EmptyOffsetProbe);
    (first, second)
}

#[test]
fn sqlite_resume_overlap_and_checkpoint_keep_original_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coverage.sqlite");
    let (request, captured) = fixture();
    let (first, second) = pages(captured);
    let expected = [
        first.candles[0].clone(),
        first.candles[1].clone(),
        second.candles[1].clone(),
    ];
    let key;
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut job = open(&journal, request.clone(), "desk", 1, 1);
        key = job.key().clone();
        assert!(job.ingest(first.clone()).unwrap());
        assert!(!job.ingest(first.clone()).unwrap());
        assert_eq!(job.job().ingested_cursor(), 1);
        assert_eq!(job.job().applied_cursor(), 0);
        assert!(job.apply().is_err());
        assert_eq!(journal.cursor(&key.stream).unwrap(), 1);
        assert!(journal.checkpoint(&key, None).unwrap().is_none());
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut job = open(&journal, request.clone(), "desk", 1, 1);
        assert_eq!(job.job().next_cursor(), Some(&label("2")));
        assert_eq!(job.job().ingested_cursor(), 1);
        assert_eq!(job.job().applied_cursor(), 0);
        assert!(!job.ingest(first).unwrap());
        assert!(job.ingest(second.clone()).unwrap());
        assert!(!job.ingest(second).unwrap());
        assert_eq!(job.job().candles().cloned().collect::<Vec<_>>(), expected);
        assert!(job.job().coverage().complete());
        assert_eq!(job.job().ingested_cursor(), 2);
        assert_eq!(job.job().applied_cursor(), 0);
        let records = journal.read(&key.stream, 0, 10).unwrap();
        assert_eq!(
            records
                .iter()
                .map(|record| record.sequence)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(job.apply().unwrap());
        assert!(!job.apply().unwrap());
        assert_eq!(
            journal
                .checkpoint(&key, None)
                .unwrap()
                .unwrap()
                .applied_cursor,
            2
        );
    }
    let journal = SqliteJournal::open(&path).unwrap();
    let job = open(&journal, request, "desk", 1, 1);
    assert_eq!(job.job().ingested_cursor(), 2);
    assert_eq!(job.job().applied_cursor(), 2);
    assert!(job.job().coverage().complete());
    assert_eq!(job.job().candles().cloned().collect::<Vec<_>>(), expected);
}

#[test]
fn hole_below_maximum_and_provisional_bar_survive_restart_without_apply() {
    for provisional in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coverage.sqlite");
        let (request, captured) = fixture();
        let mut page = captured;
        page.end = PageEnd::End(Terminator::EmptyOffsetProbe);
        if provisional {
            page.candles[0].finality = Finality::Provisional;
        } else {
            page.candles.remove(0);
        }
        let expected_gap = if provisional {
            GapKind::ProvisionalBar
        } else {
            GapKind::MissingBar
        };
        for restart in 0..2 {
            let journal = SqliteJournal::open(&path).unwrap();
            let mut job = open(&journal, request.clone(), "desk", 1, 1);
            if restart == 0 {
                assert!(job.ingest(page.clone()).unwrap());
            }
            assert_eq!(
                job.job().coverage().gaps,
                vec![(request.slots()[0], expected_gap)]
            );
            assert_eq!(job.job().candles().last().unwrap().slot, request.slots()[2]);
            assert!(job.apply().is_err());
            assert_eq!(job.job().applied_cursor(), 0);
            assert!(journal.checkpoint(job.key(), None).unwrap().is_none());
        }
    }
}

#[test]
fn changed_schedule_rejected_but_binding_normalization_and_generation_are_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SqliteJournal::open(dir.path().join("coverage.sqlite")).unwrap();
    let (request, captured) = fixture();
    let (first, _) = pages(captured);
    let mut original = open(&journal, request.clone(), "desk", 1, 1);
    assert!(original.ingest(first).unwrap());
    let original_key = original.key().clone();
    drop(original);

    let changed = HistoryRequest::new(
        request.series().clone(),
        request.scope().clone(),
        request.range(),
        request.slots()[1..].to_vec(),
    )
    .unwrap();
    assert!(RecordedBackfill::open(
        &journal,
        changed,
        &label("desk"),
        NonZeroU32::new(1).unwrap(),
        NonZeroU64::new(1).unwrap()
    )
    .is_err());

    let mut scope = request.scope().clone();
    scope.mapping_version += 1;
    let other_binding = HistoryRequest::new(
        request.series().clone(),
        scope,
        request.range(),
        request.slots().to_vec(),
    )
    .unwrap();
    for (req, namespace, normalization, generation) in [
        (other_binding, "desk", 1, 1),
        (request.clone(), "other-desk", 1, 1),
        (request.clone(), "desk", 2, 1),
        (request.clone(), "desk", 1, 2),
    ] {
        let isolated = open(&journal, req, namespace, normalization, generation);
        assert_ne!(isolated.key(), &original_key);
        assert_eq!(isolated.job().ingested_cursor(), 0);
        assert_eq!(isolated.job().applied_cursor(), 0);
        assert!(isolated.job().next_cursor().is_none());
    }
}

#[test]
fn bad_page_and_conflicting_write_do_not_advance_and_corruption_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coverage.sqlite");
    let (request, captured) = fixture();
    let (first, mut bad) = pages(captured);
    let journal = SqliteJournal::open(&path).unwrap();
    let mut job = open(&journal, request.clone(), "desk", 1, 1);
    assert!(job.ingest(first).unwrap());
    bad.cursor = Some(label("wrong"));
    assert!(job.ingest(bad.clone()).is_err());
    bad.cursor = Some(label("2"));
    bad.candles = vec![bad.candles[0].clone(); 129];
    assert!(job.ingest(bad).is_err());
    assert_eq!(job.job().ingested_cursor(), 1);
    assert_eq!(job.job().next_cursor(), Some(&label("2")));
    assert_eq!(journal.cursor(&job.key().stream).unwrap(), 1);

    // An external writer occupying the next immutable sequence makes a
    // subsequent write fail deterministically; it is also malformed recovery input.
    let stream = job.key().stream.clone();
    journal
        .append(
            &stream,
            &[Record {
                sequence: 2,
                timestamp: 0,
                revision: 1,
                payload: b"not a history page".to_vec(),
            }],
        )
        .unwrap();
    let (_, captured) = fixture();
    let (_, second) = pages(captured);
    assert!(job.ingest(second).is_err());
    assert_eq!(job.job().ingested_cursor(), 1);
    assert_eq!(job.job().next_cursor(), Some(&label("2")));
    drop(job);
    drop(journal);
    let journal = SqliteJournal::open(&path).unwrap();
    assert!(RecordedBackfill::open(
        &journal,
        request,
        &label("desk"),
        NonZeroU32::new(1).unwrap(),
        NonZeroU64::new(1).unwrap()
    )
    .is_err());
}

#[test]
fn append_pressure_and_lost_ack_require_the_right_retry_boundary() {
    for fault in [Fault::QueueFull, Fault::Nack, Fault::LostAck] {
        let journal = PressureJournal::default();
        let (request, captured) = fixture();
        let (first, second) = pages(captured);
        let mut job = open(&journal, request.clone(), "desk", 1, 1);
        let key = job.key().clone();
        journal.reject_next(JournalOperation::Append, fault);
        let error = job.ingest(first.clone()).unwrap_err();
        assert!(matches!(
            error,
            RecordedError::Journal(JournalError::QueueFull | JournalError::WorkerUnavailable)
        ));
        let persisted = u64::from(fault == Fault::LostAck);
        assert_eq!(job.job().ingested_cursor(), 0);
        assert_eq!(job.job().applied_cursor(), 0);
        assert_eq!(journal.cursor(&key.stream).unwrap(), persisted);
        assert!(journal.checkpoint(&key, None).unwrap().is_none());
        if fault == Fault::QueueFull {
            assert!(matches!(
                error,
                RecordedError::Journal(JournalError::QueueFull)
            ));
            assert!(job.ingest(first.clone()).unwrap());
        } else {
            assert!(matches!(
                error,
                RecordedError::Journal(JournalError::WorkerUnavailable)
            ));
            assert!(matches!(
                job.ingest(first.clone()),
                Err(RecordedError::ReopenRequired)
            ));
            assert!(matches!(job.apply(), Err(RecordedError::ReopenRequired)));
            drop(job);
            job = open(&journal, request.clone(), "desk", 1, 1);
            assert_eq!(job.job().ingested_cursor(), persisted as usize);
            assert_eq!(job.ingest(first.clone()).unwrap(), persisted == 0);
        }
        assert!(!job.ingest(first).unwrap());
        assert!(job.ingest(second.clone()).unwrap());
        assert!(!job.ingest(second).unwrap());
        assert!(job.job().coverage().complete());
        assert!(job.apply().unwrap());
        assert!(!job.apply().unwrap());
        assert_eq!(journal.cursor(&key.stream).unwrap(), 2);
        assert_eq!(journal.read(&key.stream, 0, 10).unwrap().len(), 2);
        assert_eq!(
            journal
                .checkpoint(&key, None)
                .unwrap()
                .unwrap()
                .applied_cursor,
            2
        );
        drop(job);
        let mut reopened = open(&journal, request, "desk", 1, 1);
        assert_eq!(reopened.job().ingested_cursor(), 2);
        assert_eq!(reopened.job().applied_cursor(), 2);
        assert!(!reopened.apply().unwrap());
        assert_eq!(journal.committed_count(), 1);
    }
}

#[test]
fn commit_pressure_and_lost_ack_require_the_right_retry_boundary() {
    for fault in [Fault::QueueFull, Fault::Nack, Fault::LostAck] {
        let journal = PressureJournal::default();
        let (request, captured) = fixture();
        let (first, second) = pages(captured);
        let mut job = open(&journal, request.clone(), "desk", 1, 1);
        assert!(job.ingest(first).unwrap());
        assert!(job.ingest(second.clone()).unwrap());
        let key = job.key().clone();
        journal.reject_next(JournalOperation::Commit, fault);
        let error = job.apply().unwrap_err();
        assert_eq!(job.job().ingested_cursor(), 2);
        assert_eq!(job.job().applied_cursor(), 0);
        assert_eq!(journal.cursor(&key.stream).unwrap(), 2);
        assert_eq!(
            journal
                .checkpoint(&key, None)
                .unwrap()
                .map(|cp| cp.applied_cursor),
            (fault == Fault::LostAck).then_some(2)
        );
        if fault == Fault::QueueFull {
            assert!(matches!(
                error,
                RecordedError::Journal(JournalError::QueueFull)
            ));
            assert!(job.apply().unwrap());
        } else {
            assert!(matches!(
                error,
                RecordedError::Journal(JournalError::WorkerUnavailable)
            ));
            assert!(matches!(job.apply(), Err(RecordedError::ReopenRequired)));
            assert!(matches!(
                job.ingest(second.clone()),
                Err(RecordedError::ReopenRequired)
            ));
            drop(job);
            job = open(&journal, request.clone(), "desk", 1, 1);
            assert_eq!(
                job.job().applied_cursor(),
                if fault == Fault::LostAck { 2 } else { 0 }
            );
            assert_eq!(job.apply().unwrap(), fault != Fault::LostAck);
        }
        assert!(!job.apply().unwrap());
        assert!(!job.ingest(second).unwrap());
        assert_eq!(job.job().applied_cursor(), 2);
        assert_eq!(journal.read(&key.stream, 0, 10).unwrap().len(), 2);
        assert_eq!(
            journal
                .checkpoint(&key, None)
                .unwrap()
                .unwrap()
                .applied_cursor,
            2
        );
        drop(job);
        let mut reopened = open(&journal, request, "desk", 1, 1);
        assert_eq!(reopened.job().ingested_cursor(), 2);
        assert_eq!(reopened.job().applied_cursor(), 2);
        assert!(!reopened.apply().unwrap());
        assert_eq!(journal.committed_count(), 1);
    }
}

#[test]
fn incomplete_or_transplanted_coverage_checkpoint_refuses_reopen() {
    let (request, captured) = fixture();
    let (first, second) = pages(captured);
    let source = PressureJournal::default();
    let mut complete = open(&source, request.clone(), "source", 1, 1);
    complete.ingest(first.clone()).unwrap();
    complete.ingest(second.clone()).unwrap();
    complete.apply().unwrap();
    let source_checkpoint = source.checkpoint(complete.key(), None).unwrap().unwrap();

    for incomplete in [true, false] {
        let journal = PressureJournal::default();
        let mut job = open(&journal, request.clone(), "destination", 1, 1);
        job.ingest(first.clone()).unwrap();
        if !incomplete {
            job.ingest(second.clone()).unwrap();
        }
        let key = job.key().clone();
        let checkpoint = Checkpoint {
            applied_cursor: if incomplete { 1 } else { 2 },
            state: source_checkpoint.state.clone(),
        };
        journal.commit(&key, 0, &checkpoint, &[]).unwrap();
        drop(job);
        assert!(matches!(
            RecordedBackfill::open(
                &journal,
                request.clone(),
                &label("destination"),
                NonZeroU32::new(1).unwrap(),
                NonZeroU64::new(1).unwrap()
            ),
            Err(RecordedError::Corrupt)
        ));
    }
}

fn extended_tail(request: &HistoryRequest) -> HistoryRequest {
    let start = request.range().start();
    let slots = (0..5)
        .map(|day| TimeRange::new(start + day * 86_400, start + (day + 1) * 86_400).unwrap())
        .collect();
    HistoryRequest::new(
        request.series().clone(),
        request.scope().clone(),
        TimeRange::new(start, start + 5 * 86_400).unwrap(),
        slots,
    )
    .unwrap()
}

fn changed_close(candle: &mut Candle) {
    candle.values.close = if candle.values.close == candle.values.high {
        candle.values.low
    } else {
        candle.values.high
    };
}

// These sequence numbers and revisions are synthetic test evidence, not a
// claim that MOEX ISS supplies a contiguous subscription sequence or cut.
fn current_events(first: &HistoryPage, tail: &HistoryRequest) -> Vec<BufferedCandle> {
    let mut correction = first.candles[0].clone();
    correction.provenance.native_revision = Some(41);
    correction.provenance.observed_at += 100;
    changed_close(&mut correction);
    assert_ne!(correction.values.close, first.candles[0].values.close);
    let duplicate = first.candles[1].clone();
    let mut next = first.candles[1].clone();
    next.slot = tail.slots()[3];
    next.provenance.native_id = label("synthetic-slot-3");
    next.provenance.native_revision = Some(1);
    next.provenance.observed_at += 300;
    next.provenance.source_time = Some(next.slot.start());
    next.provenance.source_end = Some(next.slot.end());
    let mut newer = next.clone();
    newer.provenance.native_revision = Some(2);
    newer.provenance.observed_at += 100;
    changed_close(&mut newer);
    vec![
        BufferedCandle {
            candle: correction,
            sequence: 11,
        },
        BufferedCandle {
            candle: duplicate,
            sequence: 12,
        },
        BufferedCandle {
            candle: next,
            sequence: 13,
        },
        BufferedCandle {
            candle: newer,
            sequence: 14,
        },
    ]
}

fn assert_ledger_cut(
    actual: &CandleLedger,
    history: &Backfill,
    events: &[BufferedCandle],
    through: u64,
) {
    let request = history.request();
    let mut expected = CandleLedger::new(request.series().clone(), request.scope().clone());
    for candle in history.candles() {
        expected
            .record(request.series(), candle.clone(), RevisionPolicy::NativeOnly)
            .unwrap();
    }
    for event in events.iter().filter(|event| event.sequence <= through) {
        expected
            .record(
                request.series(),
                event.candle.clone(),
                RevisionPolicy::NativeOnly,
            )
            .unwrap();
    }
    assert_eq!(
        actual.latest().cloned().collect::<Vec<_>>(),
        expected.latest().cloned().collect::<Vec<_>>()
    );
    let base = history.candles().next().unwrap().provenance.observed_at;
    for at in [base, base + 250, base + 450] {
        assert_eq!(
            actual.as_of(at).cloned().collect::<Vec<_>>(),
            expected.as_of(at).cloned().collect::<Vec<_>>()
        );
    }
}

#[test]
fn sqlite_current_buffer_survives_backfill_and_two_barrier_cuts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("current.sqlite");
    let (request, captured) = fixture();
    let tail = extended_tail(&request);
    let (first, second) = pages(captured);
    let events = current_events(&first, &tail);
    let stream;
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut current = open(&journal, request.clone(), "desk", 1, 1)
            .follow(&tail, 10)
            .unwrap();
        stream = current.stream().to_owned();
        assert_eq!(current.len(), 0);
        assert!(current.ingest(first.clone()).unwrap());
        current.push(request.series(), &events[1]).unwrap();
        current.push(request.series(), &events[3]).unwrap();
        current.push(request.series(), &events[1]).unwrap();
        assert_eq!(current.len(), 3);
        assert!(current.snapshot(12).is_err());
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut current = open(&journal, request.clone(), "desk", 1, 1)
            .follow(&tail, 10)
            .unwrap();
        assert_eq!(current.stream(), stream);
        assert_eq!(current.len(), 3);
        assert_eq!(current.history().ingested_cursor(), 1);
        assert!(current.ingest(second.clone()).unwrap());
        assert!(current.apply().unwrap());
        assert!(matches!(
            current.snapshot(12),
            Err(RecordedError::Handoff(HandoffError::Barrier(
                BarrierError::SequenceGap { missing: 11, .. }
            )))
        ));
        current.push(request.series(), &events[0]).unwrap();
        let (ledger, quality) = current.snapshot(12).unwrap();
        assert_eq!(
            quality,
            HandoffQuality::VerifiedBarrier(BarrierPosition {
                covered_through: 10,
                through: 12
            })
        );
        assert_ledger_cut(&ledger, current.history(), &events, 12);
        assert!(matches!(
            current.snapshot(14),
            Err(RecordedError::Handoff(HandoffError::Barrier(
                BarrierError::SequenceGap { missing: 13, .. }
            )))
        ));
        current.push(request.series(), &events[2]).unwrap();
        assert_eq!(current.len(), 5);
        let (ledger, quality) = current.snapshot(14).unwrap();
        assert_eq!(
            quality,
            HandoffQuality::VerifiedBarrier(BarrierPosition {
                covered_through: 10,
                through: 14
            })
        );
        assert_ledger_cut(&ledger, current.history(), &events, 14);
        assert!(matches!(
            current.snapshot(15),
            Err(RecordedError::Handoff(HandoffError::Barrier(
                BarrierError::SequenceGap { missing: 15, .. }
            )))
        ));
    }
    let journal = SqliteJournal::open(&path).unwrap();
    let current = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&tail, 10)
        .unwrap();
    assert_eq!(current.len(), 5);
    assert_eq!(current.history().applied_cursor(), 2);
    for through in [12, 14] {
        let (ledger, quality) = current.snapshot(through).unwrap();
        assert_eq!(
            quality,
            HandoffQuality::VerifiedBarrier(BarrierPosition {
                covered_through: 10,
                through
            })
        );
        assert_ledger_cut(&ledger, current.history(), &events, through);
    }
}

#[test]
fn current_buffer_rejects_identity_schedule_cut_and_conflicting_sequence() {
    let journal = PressureJournal::default();
    let (request, captured) = fixture();
    let (first, second) = pages(captured);
    let events = current_events(&first, &extended_tail(&request));
    let mut current = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .unwrap();
    let wrong = SeriesId::stock("MOEX", "TQBR", "GAZP", "moex.iss").unwrap();
    assert!(current.push(&wrong, &events[0]).is_err());
    let mut wrong_scope = events[0].clone();
    wrong_scope.candle.provenance.scope.epoch += 1;
    assert!(current.push(request.series(), &wrong_scope).is_err());
    assert_eq!(current.len(), 0);
    current.ingest(first).unwrap();
    current.ingest(second).unwrap();
    current.apply().unwrap();
    current.push(request.series(), &events[0]).unwrap();
    let mut conflict = events[0].clone();
    changed_close(&mut conflict.candle);
    if current.push(request.series(), &conflict).is_ok() {
        assert!(matches!(
            current.snapshot(11),
            Err(RecordedError::Handoff(HandoffError::Barrier(
                BarrierError::ConflictingSequence
            )))
        ));
    } else {
        assert_eq!(current.len(), 1);
        assert!(current.snapshot(11).is_ok());
    }
    drop(current);
    assert!(open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 9)
        .is_err());
    let changed = HistoryRequest::new(
        request.series().clone(),
        request.scope().clone(),
        request.range(),
        request.slots()[1..].to_vec(),
    )
    .unwrap();
    assert!(open(&journal, request.clone(), "desk", 1, 1)
        .follow(&changed, 10)
        .is_err());
}

#[test]
fn current_buffer_queuefull_retries_but_uncertain_append_requires_reopen() {
    for fault in [Fault::QueueFull, Fault::Nack, Fault::LostAck] {
        let journal = PressureJournal::default();
        let (request, captured) = fixture();
        let (first, _) = pages(captured);
        let events = current_events(&first, &extended_tail(&request));
        let mut current = open(&journal, request.clone(), "desk", 1, 1)
            .follow(&request, 10)
            .unwrap();
        let stream = current.stream().to_owned();
        journal.reject_next(JournalOperation::Append, fault);
        let result = current.push(request.series(), &events[0]);
        let persisted = if fault == Fault::LostAck { 1_usize } else { 0 };
        assert!(matches!(
            result,
            Err(RecordedError::Journal(
                JournalError::QueueFull | JournalError::WorkerUnavailable
            ))
        ));
        assert_eq!(current.len(), 0);
        assert_eq!(journal.cursor(&stream).unwrap(), 1 + persisted as u64);
        if fault == Fault::QueueFull {
            assert!(matches!(
                result,
                Err(RecordedError::Journal(JournalError::QueueFull))
            ));
            current.push(request.series(), &events[0]).unwrap();
        } else {
            assert!(matches!(
                result,
                Err(RecordedError::Journal(JournalError::WorkerUnavailable))
            ));
            assert!(matches!(
                current.push(request.series(), &events[0]),
                Err(RecordedError::ReopenRequired)
            ));
            drop(current);
            current = open(&journal, request.clone(), "desk", 1, 1)
                .follow(&request, 10)
                .unwrap();
            assert_eq!(current.len(), persisted);
            if persisted == 0 {
                current.push(request.series(), &events[0]).unwrap();
            }
        }
        assert_eq!(current.len(), 1);
        assert_eq!(journal.cursor(&stream).unwrap(), 2);
        drop(current);
        let reopened = open(&journal, request.clone(), "desk", 1, 1)
            .follow(&request, 10)
            .unwrap();
        assert_eq!(reopened.len(), 1);
    }
}

#[test]
fn current_buffer_enforces_arrival_limit_after_reopen() {
    const LIMIT: usize = 4096;
    let journal = PressureJournal::default();
    let (request, captured) = fixture();
    let (first, second) = pages(captured);
    let mut event = current_events(&first, &extended_tail(&request))[1].clone();
    let mut current = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .unwrap();
    assert!(current.ingest(first).unwrap());
    assert!(current.ingest(second).unwrap());
    assert!(current.apply().unwrap());
    let stream = current.stream().to_owned();
    for index in 0..LIMIT {
        event.sequence = 11 + index as u64;
        current.push(request.series(), &event).unwrap();
    }
    assert_eq!(current.len(), LIMIT);
    current.refresh(10 + LIMIT as u64).unwrap();
    event.sequence += 1;
    assert!(current.push(request.series(), &event).is_err());
    assert_eq!(current.status(), CurrentStatus::Degraded { missing: None });
    assert_eq!(current.published().unwrap().0.through, 10 + LIMIT as u64);
    assert!(matches!(
        current.refresh(10 + LIMIT as u64),
        Err(CurrentRefreshError::Regressed { .. })
    ));
    assert_eq!(current.len(), LIMIT);
    assert_eq!(journal.cursor(&stream).unwrap(), LIMIT as u64 + 1);
    drop(current);
    journal.take_reads();
    let mut reopened = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .unwrap();
    let reopen_calls = journal.take_reads().calls;
    assert!(
        (1..=150).contains(&reopen_calls),
        "reopen: {reopen_calls} calls"
    );
    assert_eq!(reopened.len(), LIMIT);
    let (ledger, quality) = reopened.snapshot(10 + LIMIT as u64).unwrap();
    let snapshot_calls = journal.take_reads().calls;
    assert!(
        (1..=150).contains(&snapshot_calls),
        "snapshot: {snapshot_calls} calls"
    );
    assert_eq!(
        quality,
        HandoffQuality::VerifiedBarrier(BarrierPosition {
            covered_through: 10,
            through: 10 + LIMIT as u64
        })
    );
    assert_eq!(
        ledger.latest().cloned().collect::<Vec<_>>(),
        reopened.history().candles().cloned().collect::<Vec<_>>()
    );
    assert!(reopened.push(request.series(), &event).is_err());
    assert_eq!(journal.cursor(&stream).unwrap(), LIMIT as u64 + 1);
}

#[test]
fn current_publication_retains_verified_cut_until_full_gap_recovery() {
    let journal = PressureJournal::default();
    let (request, captured) = fixture();
    let tail = extended_tail(&request);
    let (first, second) = pages(captured);
    let events = current_events(&first, &tail);
    let mut current = open(&journal, request.clone(), "status-gap", 1, 1)
        .follow(&tail, 10)
        .unwrap();
    assert_eq!(current.status(), CurrentStatus::Recovering);
    assert!(current.published().is_none());
    current.ingest(first).unwrap();
    current.ingest(second).unwrap();
    current.apply().unwrap();
    for event in [&events[0], &events[1], &events[3]] {
        current.push(request.series(), event).unwrap();
    }
    // A durable 14 does not turn the advertised 12 into a gap.
    current.refresh(12).unwrap();
    assert_eq!(current.status(), CurrentStatus::Verified { through: 12 });
    let (position, ledger) = current.published().unwrap();
    assert_eq!(position.through, 12);
    assert_ledger_cut(ledger, current.history(), &events, 12);
    assert!(matches!(
        current.refresh(14),
        Err(CurrentRefreshError::Recorded(RecordedError::Handoff(
            HandoffError::Barrier(BarrierError::SequenceGap { missing: 13, .. })
        )))
    ));
    assert_eq!(
        current.status(),
        CurrentStatus::Degraded { missing: Some(13) }
    );
    assert_eq!(current.published().unwrap().0.through, 12);
    assert!(current.snapshot(12).is_ok());
    assert_eq!(
        current.status(),
        CurrentStatus::Degraded { missing: Some(13) }
    );
    assert!(matches!(
        current.refresh(12),
        Err(CurrentRefreshError::Regressed { minimum: 14, .. })
    ));
    current.push(request.series(), &events[2]).unwrap();
    assert_eq!(
        current.status(),
        CurrentStatus::Degraded { missing: Some(13) }
    );
    current.refresh(14).unwrap();
    assert_eq!(current.status(), CurrentStatus::Verified { through: 14 });
    assert_ledger_cut(
        current.published().unwrap().1,
        current.history(),
        &events,
        14,
    );
    current.push(request.series(), &events[3]).unwrap();
    assert_eq!(current.status(), CurrentStatus::Recovering);
    assert_eq!(current.published().unwrap().0.through, 14);
    current.refresh(14).unwrap();
    assert_eq!(current.status(), CurrentStatus::Verified { through: 14 });
}

#[test]
fn current_backpressure_and_refusal_require_retry_and_monotone_verification() {
    let journal = PressureJournal::default();
    let (request, captured) = fixture();
    let tail = extended_tail(&request);
    let (first, second) = pages(captured);
    let events = current_events(&first, &tail);
    let mut current = open(&journal, request.clone(), "status-pressure", 1, 1)
        .follow(&tail, 10)
        .unwrap();
    current.ingest(first).unwrap();
    current.ingest(second).unwrap();
    current.apply().unwrap();
    current.refresh(10).unwrap();
    journal.reject_next(JournalOperation::Append, Fault::QueueFull);
    assert!(matches!(
        current.push(request.series(), &events[0]),
        Err(RecordedError::Journal(JournalError::QueueFull))
    ));
    assert_eq!(
        current.status(),
        CurrentStatus::Backpressure { sequence: Some(11) }
    );
    assert!(matches!(
        current.refresh(10),
        Err(CurrentRefreshError::Regressed { minimum: 11, .. })
    ));
    assert_eq!(
        current.status(),
        CurrentStatus::Backpressure { sequence: Some(11) }
    );
    assert!(matches!(
        current.refresh(11),
        Err(CurrentRefreshError::Recorded(RecordedError::Handoff(
            HandoffError::Barrier(BarrierError::SequenceGap { missing: 11, .. })
        )))
    ));
    assert_eq!(
        current.status(),
        CurrentStatus::Degraded { missing: Some(11) }
    );
    assert_eq!(current.published().unwrap().0.through, 10);
    current.push(request.series(), &events[0]).unwrap();
    assert_eq!(
        current.status(),
        CurrentStatus::Degraded { missing: Some(11) }
    );
    assert!(matches!(
        current.refresh(10),
        Err(CurrentRefreshError::Regressed { minimum: 11, .. })
    ));
    current.refresh(11).unwrap();
    assert_eq!(current.status(), CurrentStatus::Verified { through: 11 });

    let wrong = SeriesId::stock("MOEX", "TQBR", "GAZP", "moex.iss").unwrap();
    assert!(current.push(&wrong, &events[1]).is_err());
    assert_eq!(current.status(), CurrentStatus::Degraded { missing: None });
    current.push(request.series(), &events[1]).unwrap();
    assert!(matches!(
        current.refresh(11),
        Err(CurrentRefreshError::Regressed { minimum: 12, .. })
    ));
    current.refresh(12).unwrap();
    assert_eq!(current.status(), CurrentStatus::Verified { through: 12 });
    // A refused duplicate can look complete in the durable buffer; the
    // rejected delivery still has to be retried before publication.
    journal.reject_next(JournalOperation::Append, Fault::QueueFull);
    assert!(current.push(request.series(), &events[1]).is_err());
    assert!(matches!(
        current.refresh(12),
        Err(CurrentRefreshError::Pending { sequence: 12 })
    ));
    assert_eq!(current.status(), CurrentStatus::Degraded { missing: None });
    current.push(request.series(), &events[1]).unwrap();
    current.refresh(12).unwrap();
    assert_eq!(current.status(), CurrentStatus::Verified { through: 12 });
}

#[test]
fn current_uncertain_write_requires_reopen_and_reverification() {
    for fault in [Fault::Nack, Fault::LostAck] {
        let journal = PressureJournal::default();
        let (request, captured) = fixture();
        let tail = extended_tail(&request);
        let (first, second) = pages(captured);
        let events = current_events(&first, &tail);
        let mut current = open(&journal, request.clone(), "status-uncertain", 1, 1)
            .follow(&tail, 10)
            .unwrap();
        current.ingest(first).unwrap();
        current.ingest(second).unwrap();
        current.apply().unwrap();
        current.refresh(10).unwrap();
        journal.reject_next(JournalOperation::Append, fault);
        assert!(current.push(request.series(), &events[0]).is_err());
        assert_eq!(current.status(), CurrentStatus::Degraded { missing: None });
        assert_eq!(current.published().unwrap().0.through, 10);
        assert!(matches!(
            current.refresh(11),
            Err(CurrentRefreshError::Recorded(RecordedError::ReopenRequired))
        ));
        drop(current);
        let mut reopened = open(&journal, request.clone(), "status-uncertain", 1, 1)
            .follow(&tail, 10)
            .unwrap();
        assert_eq!(reopened.status(), CurrentStatus::Recovering);
        assert!(reopened.published().is_none());
        if fault == Fault::Nack {
            reopened.push(request.series(), &events[0]).unwrap();
        }
        reopened.refresh(11).unwrap();
        assert_eq!(reopened.status(), CurrentStatus::Verified { through: 11 });
        assert_ledger_cut(
            reopened.published().unwrap().1,
            reopened.history(),
            &events,
            11,
        );
    }
}

#[test]
fn current_conflicting_delivery_degrades_without_replacing_publication() {
    let journal = PressureJournal::default();
    let (request, captured) = fixture();
    let tail = extended_tail(&request);
    let (first, second) = pages(captured);
    let events = current_events(&first, &tail);
    let mut current = open(&journal, request.clone(), "status-conflict", 1, 1)
        .follow(&tail, 10)
        .unwrap();
    current.ingest(first).unwrap();
    current.ingest(second).unwrap();
    current.apply().unwrap();
    current.refresh(10).unwrap();
    current.push(request.series(), &events[0]).unwrap();
    let mut conflict = events[0].clone();
    changed_close(&mut conflict.candle);
    current.push(request.series(), &conflict).unwrap();
    assert!(matches!(
        current.refresh(11),
        Err(CurrentRefreshError::Recorded(RecordedError::Handoff(
            HandoffError::Barrier(BarrierError::ConflictingSequence)
        )))
    ));
    assert_eq!(current.status(), CurrentStatus::Degraded { missing: None });
    assert_eq!(current.published().unwrap().0.through, 10);
}

#[test]
fn current_buffer_enforces_nested_payload_byte_limit_before_count_limit() {
    const BYTE_LIMIT: usize = 8 * 1024 * 1024;
    const COUNT_LIMIT: usize = 4096;
    let journal = PressureJournal::default();
    let (request, captured) = fixture();
    let (first, _) = pages(captured);
    let mut event = current_events(&first, &extended_tail(&request))[1].clone();
    // Escaping makes the actual nested JSON payload much larger than the label.
    event.candle.provenance.native_id = label(&"\\\"".repeat(8192));
    let partition =
        CandlePartition::new(&request, &label("desk"), NonZeroU32::new(1).unwrap()).unwrap();
    let mut current = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .unwrap();
    let stream = current.stream().to_owned();
    let mut accepted = 0;
    let mut bytes = 0;
    loop {
        event.sequence = 11 + accepted as u64;
        let payload = partition
            .encode(
                request.series(),
                &event.candle,
                Acceptance {
                    sequence: NonZeroU64::new(accepted as u64 + 2).unwrap(),
                    source_sequence: Some(event.sequence),
                    revision: 1,
                    available_at: None,
                },
            )
            .unwrap()
            .record
            .payload;
        assert!(payload.len() < 64 * 1024);
        if bytes + payload.len() > BYTE_LIMIT {
            assert!(matches!(
                current.push(request.series(), &event),
                Err(RecordedError::Evidence(CoverageError::LimitsExceeded))
            ));
            break;
        }
        assert!(accepted < COUNT_LIMIT);
        current.push(request.series(), &event).unwrap();
        let stored = journal.read(&stream, accepted as u64 + 1, 1).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].payload, payload);
        bytes += payload.len();
        accepted += 1;
    }
    assert!(accepted > 1 && accepted < COUNT_LIMIT);
    assert!(bytes <= BYTE_LIMIT);
    assert_eq!(current.len(), accepted);
    assert_eq!(journal.cursor(&stream).unwrap(), accepted as u64 + 1);
    drop(current);
    let mut reopened = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .unwrap();
    assert_eq!(reopened.len(), accepted);
    assert!(matches!(
        reopened.push(request.series(), &event),
        Err(RecordedError::Evidence(CoverageError::LimitsExceeded))
    ));
    assert_eq!(journal.cursor(&stream).unwrap(), accepted as u64 + 1);
}

#[test]
fn current_buffer_reopen_rejects_malformed_arrival() {
    let journal = PressureJournal::default();
    let (request, _) = fixture();
    let current = open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .unwrap();
    let stream = current.stream().to_owned();
    drop(current);
    journal
        .append(
            &stream,
            &[Record {
                sequence: 2,
                timestamp: 0,
                revision: 1,
                payload: b"not a current candle".to_vec(),
            }],
        )
        .unwrap();
    assert!(open(&journal, request.clone(), "desk", 1, 1)
        .follow(&request, 10)
        .is_err());
}

#[derive(Clone, Default)]
struct ScriptTransport {
    responses: std::sync::Arc<
        std::sync::Mutex<std::collections::VecDeque<Result<ReadResponse, ProviderError>>>,
    >,
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl ScriptTransport {
    fn push(&self, response: Result<ReadResponse, ProviderError>) {
        self.responses.lock().unwrap().push_back(response);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl ReadTransport for ScriptTransport {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        self.calls
            .lock()
            .unwrap()
            .push(request.path_and_query.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("script exhausted")
    }
}

struct OtherProvider<'a> {
    inner: &'a dyn MarketDataProvider,
    definition: ProviderDefinition,
}

impl MarketDataProvider for OtherProvider<'_> {
    fn definition(&self) -> &ProviderDefinition {
        &self.definition
    }

    fn connection(&self) -> &Connection {
        self.inner.connection()
    }

    fn describe_capabilities(&self, series: &SeriesId, at: i64) -> CapabilitySnapshot {
        self.inner.describe_capabilities(series, at)
    }

    fn resolve_instrument(
        &self,
        symbol: &Label,
        at: i64,
    ) -> Result<ProviderSymbolMapping, ProviderError> {
        self.inner.resolve_instrument(symbol, at)
    }

    fn get_history(
        &self,
        request: &HistoryRequest,
        cursor: Option<&Label>,
    ) -> Result<HistoryPage, ProviderError> {
        self.inner.get_history(request, cursor)
    }

    fn health(&self) -> Health {
        self.inner.health()
    }
}

fn response(
    status: u16,
    body: String,
    retry_after_seconds: Option<u64>,
    received_at: i64,
) -> Result<ReadResponse, ProviderError> {
    Ok(ReadResponse {
        status,
        body,
        retry_after_seconds,
        received_at,
    })
}

fn capture_part(start: usize, end: usize) -> String {
    let mut body: serde_json::Value = serde_json::from_str(CAPTURE).unwrap();
    let rows = body["candles"]["data"].as_array().unwrap()[start..end].to_vec();
    body["candles"]["data"] = rows.into();
    body.to_string()
}

fn capture_terminal(end: usize) -> String {
    let mut body: serde_json::Value = serde_json::from_str(&capture_part(0, end)).unwrap();
    body["candles.cursor"] = serde_json::json!({
        "columns": ["INDEX", "TOTAL", "PAGESIZE"],
        "data": [[0, end, end.max(1)]]
    });
    body.to_string()
}

fn scripted_provider(
    request: &HistoryRequest,
    transport: ScriptTransport,
    connection: &str,
    finality: FinalityPolicy,
) -> Moex<ScriptTransport> {
    Moex::new(
        Connection {
            id: label(connection),
            endpoint_profile: label("iss-public"),
            credential_reference: None,
            quota_scope: None,
        },
        vec![HistoryListing {
            mapping: ProviderSymbolMapping {
                provider: label("moex.iss"),
                instrument: request.series().shape.instrument.clone(),
                symbol: label("SBER"),
                version: 3,
                valid: request.range(),
            },
            shape: request.series().shape.clone(),
            capability: Capability {
                operation: Operation::History,
                entitlement: Entitlement::Unknown,
                storage: Entitlement::Unknown,
                freshness: Freshness::Delayed { seconds: 900 },
                available_range: Some(request.range()),
                basis: label("fixture-profile"),
            },
            native: IssListing {
                engine: label("stock"),
                market: label("shares"),
                candle_interval: 24,
                market_offset: FixedOffset::east_opt(10_800).unwrap(),
            },
        }],
        transport,
        finality,
    )
    .unwrap()
}

fn final_policy() -> FinalityPolicy {
    FinalityPolicy::CalendarElapsed {
        settlement_grace_seconds: 900,
    }
}

fn now(n: u64) -> std::time::Duration {
    std::time::Duration::from_secs(n)
}

fn pull<'a>(
    journal: &'a dyn RecoveryJournal,
    request: HistoryRequest,
    namespace: &str,
    max: usize,
) -> RecordedPull<'a> {
    RecordedPull::new(
        open(journal, request, namespace, 1, 1),
        max.try_into().unwrap(),
        now(2),
    )
}

#[test]
fn pull_sqlite_retry_quota_resume_matches_uninterrupted_and_uses_durable_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SqliteJournal::open(dir.path().join("pull.sqlite")).unwrap();
    let (request, _) = fixture();
    let transport = ScriptTransport::default();
    let received = request.range().end() + 100_000;
    transport.push(response(200, capture_part(0, 2), None, received));
    transport.push(Err(ProviderError::Unavailable));
    transport.push(response(429, String::new(), Some(9), received));
    transport.push(response(401, String::new(), None, received));
    transport.push(response(200, capture_part(2, 3), None, received));
    transport.push(response(200, capture_part(3, 3), None, received));
    let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
    let mut job = pull(&journal, request.clone(), "retry", 8);
    assert_eq!(job.step(&provider, now(0)).unwrap(), &PullStatus::Ready);
    assert_eq!(job.recorded().job().next_cursor(), Some(&label("2")));
    assert!(
        matches!(job.step(&provider, now(0)).unwrap(), PullStatus::Waiting { until, .. } if *until == now(2))
    );
    assert!(job.published().is_none());
    job.resume(now(1)).unwrap();
    job.step(&provider, now(1)).unwrap();
    assert_eq!(transport.calls().len(), 2);
    assert!(
        matches!(job.step(&provider, now(2)).unwrap(), PullStatus::Waiting { until, .. } if *until == now(11))
    );
    job.resume(now(3)).unwrap();
    job.step(&provider, now(10)).unwrap();
    assert_eq!(transport.calls().len(), 3);
    assert!(job.step(&provider, now(9)).is_err());
    assert!(matches!(
        job.step(&provider, now(11)).unwrap(),
        PullStatus::Paused(PullPause::Provider(ProviderError::AuthRequired))
    ));
    job.step(&provider, now(12)).unwrap();
    assert_eq!(transport.calls().len(), 4);
    job.resume(now(12)).unwrap();
    job.step(&provider, now(12)).unwrap();
    assert_eq!(job.recorded().job().next_cursor(), Some(&label("3")));
    assert_eq!(job.step(&provider, now(12)).unwrap(), &PullStatus::Complete);
    assert_eq!(job.published().unwrap().applied_cursor(), 3);
    assert!(transport.calls()[1..5]
        .iter()
        .all(|s| s.contains("start=2")));
    assert!(transport.calls()[5].contains("start=3"));
    let actual = job
        .published()
        .unwrap()
        .candles()
        .cloned()
        .collect::<Vec<_>>();
    drop(job);
    let reopened = pull(&journal, request.clone(), "retry", 8);
    assert_eq!(
        reopened
            .published()
            .unwrap()
            .candles()
            .cloned()
            .collect::<Vec<_>>(),
        actual
    );

    let normal = ScriptTransport::default();
    for (a, b) in [(0, 2), (2, 3), (3, 3)] {
        normal.push(response(200, capture_part(a, b), None, received));
    }
    let provider = scripted_provider(&request, normal, "free", final_policy());
    let mut baseline = pull(&journal, request, "baseline", 8);
    for _ in 0..3 {
        baseline.step(&provider, now(0)).unwrap();
    }
    assert_eq!(baseline.status(), &PullStatus::Complete);
    assert_eq!(
        baseline
            .published()
            .unwrap()
            .candles()
            .cloned()
            .collect::<Vec<_>>(),
        actual
    );
}

#[test]
fn pull_incomplete_terminal_and_provisional_are_bounded_and_never_published() {
    let (request, _) = fixture();
    for provisional in [false, true] {
        let journal = PressureJournal::default();
        let transport = ScriptTransport::default();
        let received = if provisional {
            request.range().start()
        } else {
            request.range().end() + 100_000
        };
        for _ in 0..3 {
            transport.push(response(
                200,
                capture_terminal(if provisional { 3 } else { 2 }),
                None,
                received,
            ));
        }
        let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
        let mut job = pull(&journal, request.clone(), "incomplete", 3);
        assert!(matches!(
            job.step(&provider, now(0)).unwrap(),
            PullStatus::Waiting {
                reason: PullWait::Incomplete,
                ..
            }
        ));
        assert_eq!(job.recorded().job().ingested_cursor(), 0);
        job.step(&provider, now(2)).unwrap();
        assert!(job.published().is_none());
        job.step(&provider, now(4)).unwrap();
        assert_eq!(
            job.step(&provider, now(6)).unwrap(),
            &PullStatus::Paused(PullPause::AttemptLimit)
        );
        assert_eq!(transport.calls().len(), 3);
        assert!(journal
            .checkpoint(job.recorded().key(), None)
            .unwrap()
            .is_none());
    }
}

#[test]
fn pull_empty_terminator_with_recorded_gap_needs_fresh_window() {
    let (request, _) = fixture();
    let journal = PressureJournal::default();
    let transport = ScriptTransport::default();
    let received = request.range().end() + 100_000;
    transport.push(response(200, capture_part(0, 2), None, received));
    transport.push(response(200, capture_part(3, 3), None, received));
    let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
    let mut job = pull(&journal, request, "gap-window", 5);
    job.step(&provider, now(0)).unwrap();
    assert_eq!(
        job.step(&provider, now(0)).unwrap(),
        &PullStatus::Paused(PullPause::IncompleteRecorded)
    );
    assert!(job.resume(now(100)).is_err());
    assert_eq!(job.recorded().job().ingested_cursor(), 1);
    assert!(job.published().is_none());
    assert_eq!(transport.calls().len(), 2);
}

#[test]
fn pull_journal_pressure_preserves_page_and_ambiguous_requires_reopen() {
    for fault in [Fault::QueueFull, Fault::Nack, Fault::LostAck] {
        let journal = PressureJournal::default();
        let (request, _) = fixture();
        let transport = ScriptTransport::default();
        let received = request.range().end() + 100_000;
        transport.push(response(200, capture_part(0, 3), None, received));
        let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
        let mut job = pull(&journal, request.clone(), "pressure", 5);
        journal.reject_next(JournalOperation::Append, fault);
        job.step(&provider, now(0)).unwrap();
        assert!(job.journal_error().is_some());
        assert!(job.published().is_none());
        if fault == Fault::QueueFull {
            assert_eq!(job.status(), &PullStatus::Backpressure);
            job.step(&provider, now(0)).unwrap();
            assert_eq!(transport.calls().len(), 1);
        } else {
            assert_eq!(job.status(), &PullStatus::ReopenRequired);
            assert!(job.resume(now(0)).is_err());
            job.step(&provider, now(0)).unwrap();
            assert_eq!(transport.calls().len(), 1);
            drop(job);
            job = pull(&journal, request.clone(), "pressure", 5);
            if fault == Fault::Nack {
                transport.push(response(200, capture_part(0, 3), None, received));
                job.step(&provider, now(0)).unwrap();
            }
        }
        transport.push(response(200, capture_part(3, 3), None, received));
        assert_eq!(job.step(&provider, now(0)).unwrap(), &PullStatus::Complete);
        assert!(job.published().is_some());
    }
}

#[test]
fn pull_rights_mismatch_and_overflow_fail_closed() {
    let (request, _) = fixture();
    for status in [401, 403, 404, 418] {
        let journal = PressureJournal::default();
        let transport = ScriptTransport::default();
        transport.push(response(status, String::new(), None, 0));
        let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
        let mut job = pull(&journal, request.clone(), "rights", 4);
        assert!(matches!(
            job.step(&provider, now(0)).unwrap(),
            PullStatus::Paused(PullPause::Provider(_))
        ));
        job.step(&provider, now(100)).unwrap();
        assert_eq!(transport.calls().len(), 1);
    }
    let journal = PressureJournal::default();
    let transport = ScriptTransport::default();
    let wrong = scripted_provider(&request, transport.clone(), "other", final_policy());
    let mut job = pull(&journal, request.clone(), "identity", 4);
    assert_eq!(
        job.step(&wrong, now(0)).unwrap(),
        &PullStatus::Paused(PullPause::IdentityMismatch)
    );
    assert!(transport.calls().is_empty());

    let transport = ScriptTransport::default();
    let real = scripted_provider(&request, transport.clone(), "free", final_policy());
    let mut definition = real.definition().clone();
    definition.id = label("another-provider");
    let wrong = OtherProvider {
        inner: &real,
        definition,
    };
    let mut job = pull(&journal, request.clone(), "provider-identity", 4);
    assert_eq!(
        job.step(&wrong, now(0)).unwrap(),
        &PullStatus::Paused(PullPause::IdentityMismatch)
    );
    assert!(transport.calls().is_empty());

    let transport = ScriptTransport::default();
    transport.push(response(429, String::new(), Some(u64::MAX), 0));
    let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
    let mut job = pull(&journal, request, "overflow", 4);
    assert_eq!(
        job.step(&provider, now(1)).unwrap(),
        &PullStatus::Paused(PullPause::DeadlineOverflow)
    );
    assert!(job.resume(now(2)).is_err());
    job.step(&provider, now(2)).unwrap();
    assert_eq!(transport.calls().len(), 1);
}

#[test]
fn pull_commit_pressure_and_lost_ack_need_correct_boundary() {
    for fault in [Fault::QueueFull, Fault::Nack, Fault::LostAck] {
        let journal = PressureJournal::default();
        let (request, _) = fixture();
        let transport = ScriptTransport::default();
        let received = request.range().end() + 100_000;
        transport.push(response(200, capture_terminal(3), None, received));
        let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
        let mut job = pull(&journal, request.clone(), "commit-pull", 4);
        journal.reject_next(JournalOperation::Commit, fault);
        job.step(&provider, now(0)).unwrap();
        assert!(job.published().is_none());
        if fault == Fault::QueueFull {
            assert_eq!(job.status(), &PullStatus::Backpressure);
            assert_eq!(job.step(&provider, now(0)).unwrap(), &PullStatus::Complete);
        } else {
            assert_eq!(job.status(), &PullStatus::ReopenRequired);
            assert!(job.resume(now(0)).is_err());
            drop(job);
            job = pull(&journal, request, "commit-pull", 4);
            assert_eq!(job.step(&provider, now(0)).unwrap(), &PullStatus::Complete);
        }
        assert!(job.published().is_some());
        assert_eq!(transport.calls().len(), 1);
        assert_eq!(journal.committed_count(), 1);
    }
}

#[test]
fn pull_attempt_budget_counts_successful_pages_and_resume_after_repair() {
    let journal = PressureJournal::default();
    let (request, _) = fixture();
    let transport = ScriptTransport::default();
    let received = request.range().end() + 100_000;
    transport.push(response(200, capture_part(0, 3), None, received));
    transport.push(response(200, capture_part(3, 3), None, received));
    let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
    let mut job = pull(&journal, request, "budget", 1);
    job.step(&provider, now(0)).unwrap();
    assert_eq!(
        job.step(&provider, now(0)).unwrap(),
        &PullStatus::Paused(PullPause::AttemptLimit)
    );
    assert_eq!(transport.calls().len(), 1);
    job.resume(now(0)).unwrap();
    assert_eq!(job.step(&provider, now(0)).unwrap(), &PullStatus::Complete);
    assert_eq!(transport.calls().len(), 2);
}

#[test]
fn pull_terminal_retry_repairs_unrecorded_provisional_page() {
    let journal = PressureJournal::default();
    let (request, _) = fixture();
    let transport = ScriptTransport::default();
    transport.push(response(
        200,
        capture_terminal(3),
        None,
        request.range().start(),
    ));
    transport.push(response(
        200,
        capture_terminal(3),
        None,
        request.range().end() + 100_000,
    ));
    let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
    let mut job = pull(&journal, request, "provisional-retry", 2);
    assert!(matches!(
        job.step(&provider, now(0)).unwrap(),
        PullStatus::Waiting {
            reason: PullWait::Incomplete,
            ..
        }
    ));
    assert_eq!(job.recorded().job().ingested_cursor(), 0);
    assert_eq!(job.step(&provider, now(2)).unwrap(), &PullStatus::Complete);
    assert_eq!(transport.calls().len(), 2);
    assert!(job.published().is_some());
}

#[test]
fn pull_unsupported_and_invalid_requests_never_auto_retry() {
    let (request, _) = fixture();
    for error in [
        ProviderError::Unsupported(Operation::History),
        ProviderError::InvalidRequest("invalid".into()),
        ProviderError::NotEntitled,
    ] {
        let journal = PressureJournal::default();
        let transport = ScriptTransport::default();
        transport.push(Err(error.clone()));
        let provider = scripted_provider(&request, transport.clone(), "free", final_policy());
        let mut job = pull(&journal, request.clone(), "permanent", 4);
        assert_eq!(
            job.step(&provider, now(0)).unwrap(),
            &PullStatus::Paused(PullPause::Provider(error))
        );
        job.step(&provider, now(100)).unwrap();
        assert_eq!(transport.calls().len(), 1);
        assert!(job.published().is_none());
    }
}
