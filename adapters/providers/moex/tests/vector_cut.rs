#[path = "../../../../TESTS/support/pressure_journal.rs"]
pub mod pressure_journal;

use pressure_journal::{Fault, Operation, PressureJournal};
use std::num::{NonZeroU32, NonZeroU64};
use terminal_application::journal::RecoveryJournal;
use terminal_data::{coverage::*, identity::*, provider::*, recovery::*};
use terminal_storage::SqliteJournal;

fn label(value: &str) -> Label {
    Label::new(value).unwrap()
}

// These schedules, candles and sequence positions are synthetic, not ISS guarantees.
fn fixture(symbol: &str) -> (HistoryRequest, HistoryRequest, HistoryPage) {
    let mut series = SeriesId::stock("MOEX", "TQBR", symbol, "moex.iss").unwrap();
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: label("equity-moscow"),
        version: 1,
    });
    let scope = StreamScope {
        connection: label("test"),
        stream: label("candles"),
        epoch: 1,
        mapping_version: 1,
    };
    let slot = TimeRange::new(100, 200).unwrap();
    let next = TimeRange::new(200, 300).unwrap();
    let history = HistoryRequest::new(series.clone(), scope.clone(), slot, vec![slot]).unwrap();
    let tail = HistoryRequest::new(
        series.clone(),
        scope.clone(),
        TimeRange::new(100, 300).unwrap(),
        vec![slot, next],
    )
    .unwrap();
    let candle = Candle {
        slot,
        values: Ohlcv {
            open: "10".parse().unwrap(),
            high: "12".parse().unwrap(),
            low: "9".parse().unwrap(),
            close: "10".parse().unwrap(),
            volume: "3".parse().unwrap(),
        },
        finality: Finality::Final,
        provenance: Provenance {
            scope: scope.clone(),
            native_id: label("bar-1"),
            native_revision: Some(1),
            observed_at: 300,
            source_time: Some(100),
            source_end: Some(200),
            freshness: Freshness::Historical,
        },
    };
    let page = HistoryPage {
        series,
        scope,
        requested: slot,
        cursor: None,
        end: PageEnd::End(Terminator::UnpaginatedResponse),
        candles: vec![candle],
    };
    (history, tail, page)
}

fn open<'a>(
    journal: &'a dyn RecoveryJournal,
    history: &HistoryRequest,
    tail: &'a HistoryRequest,
    covered: u64,
    namespace: &str,
    normalization: u32,
    generation: u64,
) -> RecordedCatchUp<'a> {
    RecordedBackfill::open(
        journal,
        history.clone(),
        &label(namespace),
        NonZeroU32::new(normalization).unwrap(),
        NonZeroU64::new(generation).unwrap(),
    )
    .unwrap()
    .follow(tail, covered)
    .unwrap()
}

fn event(page: &HistoryPage, sequence: u64, revision: u64) -> BufferedCandle {
    let mut candle = page.candles[0].clone();
    candle.values.close = "11".parse().unwrap();
    candle.provenance.native_revision = Some(revision);
    candle.provenance.observed_at += revision as i64;
    BufferedCandle { candle, sequence }
}

fn initialize(owner: &mut RecordedCatchUp<'_>, page: &HistoryPage) {
    owner.ingest(page.clone()).unwrap();
    owner.apply().unwrap();
}

fn values(owner: &RecordedCatchUp<'_>) -> (u64, Vec<Candle>) {
    let (position, ledger) = owner.published().unwrap();
    (position.through, ledger.latest().cloned().collect())
}

#[test]
fn atomic_different_heads_gap_late_retry_and_sqlite_reopen() {
    use terminal_data::recovery::readiness::{required_status, ScheduledInput};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vector.sqlite");
    let (ah, at, ap) = fixture("SBER");
    let (bh, bt, bp) = fixture("GAZP");
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut a = open(&journal, &ah, &at, 10, "desk", 1, 1);
        let mut b = open(&journal, &bh, &bt, 100, "desk", 1, 1);
        initialize(&mut a, &ap);
        initialize(&mut b, &bp);
        RecordedCatchUp::refresh_group(&mut [(&mut a, 10), (&mut b, 100)]).unwrap();
        let old_a = values(&a);
        let old_b = values(&b);
        a.push(ah.series(), &event(&ap, 11, 2)).unwrap();
        b.push(bh.series(), &event(&bp, 102, 3)).unwrap();
        let error = RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 102)]).unwrap_err();
        assert!(matches!(
            error,
            (
                1,
                CurrentRefreshError::Recorded(RecordedError::Handoff(HandoffError::Barrier(
                    BarrierError::SequenceGap { missing: 101, .. }
                )))
            )
        ));
        assert_eq!(values(&a), old_a);
        assert_eq!(values(&b), old_b);
        assert_ne!(a.status(), CurrentStatus::Verified { through: 11 });
        assert!(matches!(
            RecordedCatchUp::refresh_group(&mut [(&mut a, 10), (&mut b, 102)]),
            Err((0, CurrentRefreshError::Regressed { minimum: 11, .. }))
        ));
        b.push(bh.series(), &event(&bp, 101, 2)).unwrap();
        RecordedCatchUp::refresh_group(&mut [(&mut b, 102), (&mut a, 11)]).unwrap();
        assert_eq!((values(&a).0, values(&b).0), (11, 102));
        assert_ne!(values(&a).1, old_a.1);
        assert_ne!(values(&b).1, old_b.1);
        assert!(matches!(
            RecordedCatchUp::refresh_group(&mut [(&mut a, 12), (&mut b, 101)]),
            Err((1, CurrentRefreshError::Regressed { minimum: 102, .. }))
        ));
        a.refresh(11).unwrap();
    }
    let journal = SqliteJournal::open(&path).unwrap();
    let mut a = open(&journal, &ah, &at, 10, "desk", 1, 1);
    let mut b = open(&journal, &bh, &bt, 100, "desk", 1, 1);
    assert!(a.published().is_none() && b.published().is_none());
    RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 102)]).unwrap();
    assert_eq!((values(&a).0, values(&b).0), (11, 102));
    let assess = |owner: &RecordedCatchUp<'_>, request: &HistoryRequest| {
        let (_, ledger) = owner.published().unwrap();
        let operation = terminal_data::provider::Operation::Push;
        ScheduledInput {
            request,
            published: ledger,
            capability: &CapabilitySnapshot {
                series: request.series().clone(),
                connection: request.scope().connection.clone(),
                checked_at: 300,
                capabilities: vec![Capability {
                    operation,
                    entitlement: Entitlement::Granted,
                    freshness: Freshness::Realtime,
                    storage: Entitlement::Granted,
                    available_range: None,
                    basis: label("fixture"),
                }],
            },
            finality: FinalityPolicy::CalendarElapsed {
                settlement_grace_seconds: 10,
            },
            at: 400,
            sla_seconds: Some(5),
        }
        .assess(&InputRequirement {
            shape: request.series().shape.clone(),
            operation,
            history: None,
            warmup_bars: 2,
            required: true,
            require_realtime: true,
        })
        .unwrap()
    };
    assert_eq!(a.status(), CurrentStatus::Verified { through: 11 });
    let retained = assess(&a, &at);
    assert_eq!(retained.as_of, Some(200));
    assert_eq!(retained.expected_as_of, Some(300));
    assert_eq!(retained.gaps, [(at.slots()[1], GapKind::MissingBar)]);
    assert_eq!(retained.current, InputStatus::Stale);

    let mut tail = event(&ap, 12, 1);
    tail.candle.slot = at.slots()[1];
    tail.candle.provenance.native_id = label("bar-2");
    tail.candle.provenance.source_time = Some(200);
    tail.candle.provenance.source_end = Some(300);
    tail.candle.provenance.observed_at = 315;
    tail.candle.provenance.freshness = Freshness::Realtime;
    a.push(ah.series(), &tail).unwrap();
    RecordedCatchUp::refresh_group(&mut [(&mut a, 12), (&mut b, 102)]).unwrap();
    let ready = assess(&a, &at);
    let missing = assess(&b, &bt);
    assert_eq!(ready.current, InputStatus::Ready);
    assert_eq!(missing.current, InputStatus::Stale);
    assert_eq!(
        required_status([(true, ready.current), (false, missing.current)]),
        InputStatus::Ready
    );
    assert_eq!(
        required_status([(true, ready.current), (true, missing.current)]),
        InputStatus::Stale
    );
}

#[test]
fn group_limit_is_checked_before_any_demand() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SqliteJournal::open(dir.path().join("limit.sqlite")).unwrap();
    let fixtures: Vec<_> = (0..17).map(|i| fixture(&format!("S{i}"))).collect();
    let mut owners: Vec<_> = fixtures
        .iter()
        .map(|(history, tail, _)| open(&journal, history, tail, 10, "desk", 1, 1))
        .collect();
    let mut cuts: Vec<_> = owners.iter_mut().map(|owner| (owner, 11)).collect();
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut cuts),
        Err((0, CurrentRefreshError::InvalidGroup { .. }))
    ));
    drop(cuts);
    for (owner, (_, _, page)) in owners.iter_mut().zip(&fixtures) {
        initialize(owner, page);
        owner.refresh(10).unwrap();
    }
    let mut limit: Vec<_> = owners[..16].iter_mut().map(|owner| (owner, 10)).collect();
    RecordedCatchUp::refresh_group(&mut limit).unwrap();
}

#[test]
fn ambiguous_append_blocks_group_until_reopen_and_exact_reverification() {
    let journal = PressureJournal::default();
    let (ah, at, ap) = fixture("SBER");
    let (bh, bt, bp) = fixture("GAZP");
    let mut a = open(&journal, &ah, &at, 10, "desk", 1, 1);
    let mut b = open(&journal, &bh, &bt, 20, "desk", 1, 1);
    initialize(&mut a, &ap);
    initialize(&mut b, &bp);
    RecordedCatchUp::refresh_group(&mut [(&mut a, 10), (&mut b, 20)]).unwrap();
    let before = [values(&a), values(&b)];
    a.push(ah.series(), &event(&ap, 11, 2)).unwrap();
    journal.reject_next(Operation::Append, Fault::LostAck);
    assert!(b.push(bh.series(), &event(&bp, 21, 2)).is_err());
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 21)]),
        Err((
            1,
            CurrentRefreshError::Recorded(RecordedError::ReopenRequired)
        ))
    ));
    assert_eq!([values(&a), values(&b)], before);
    drop(b);
    let mut b = open(&journal, &bh, &bt, 20, "desk", 1, 1);
    assert!(b.published().is_none());
    RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 21)]).unwrap();
    assert_eq!((values(&a).0, values(&b).0), (11, 21));
}

#[test]
fn failure_advances_skipped_member_minimum_and_preserves_vector() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SqliteJournal::open(dir.path().join("skipped.sqlite")).unwrap();
    let (ah, at, ap) = fixture("SBER");
    let (bh, bt, bp) = fixture("GAZP");
    let (ch, ct, cp) = fixture("LKOH");
    let mut a = open(&journal, &ah, &at, 10, "desk", 1, 1);
    let mut b = open(&journal, &bh, &bt, 20, "desk", 1, 1);
    let mut c = open(&journal, &ch, &ct, 30, "desk", 1, 1);
    initialize(&mut a, &ap);
    initialize(&mut b, &bp);
    initialize(&mut c, &cp);
    RecordedCatchUp::refresh_group(&mut [(&mut a, 10), (&mut b, 20), (&mut c, 30)]).unwrap();
    let before = [values(&a), values(&b), values(&c)];
    a.push(ah.series(), &event(&ap, 11, 2)).unwrap();
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 21), (&mut c, 31)]),
        Err((
            1,
            CurrentRefreshError::Recorded(RecordedError::Handoff(HandoffError::Barrier(
                BarrierError::SequenceGap { missing: 21, .. }
            )))
        ))
    ));
    assert_eq!([values(&a), values(&b), values(&c)], before);
    assert_eq!(c.status(), CurrentStatus::Recovering);
    assert!(matches!(
        c.refresh(30),
        Err(CurrentRefreshError::Regressed { minimum: 31, .. })
    ));
    b.push(bh.series(), &event(&bp, 21, 2)).unwrap();
    c.push(ch.series(), &event(&cp, 31, 2)).unwrap();
    RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 21), (&mut c, 31)]).unwrap();
}

#[test]
fn invalid_groups_and_wrong_partition_do_not_publish() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SqliteJournal::open(dir.path().join("invalid.sqlite")).unwrap();
    let (ah, at, ap) = fixture("SBER");
    let (bh, bt, bp) = fixture("GAZP");
    let mut a = open(&journal, &ah, &at, 10, "desk", 1, 1);
    let mut duplicate = open(&journal, &ah, &at, 10, "desk", 1, 1);
    let mut b = open(&journal, &bh, &bt, 20, "other", 1, 1);
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut []),
        Err((0, CurrentRefreshError::InvalidGroup { .. }))
    ));
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut duplicate, 11)]),
        Err((1, CurrentRefreshError::InvalidGroup { .. }))
    ));
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut b, 21)]),
        Err((1, CurrentRefreshError::InvalidGroup { .. }))
    ));
    drop(b);
    for (normalization, generation) in [(2, 1), (1, 2)] {
        let mut incompatible = open(&journal, &bh, &bt, 20, "desk", normalization, generation);
        assert!(matches!(
            RecordedCatchUp::refresh_group(&mut [(&mut a, 11), (&mut incompatible, 21)]),
            Err((1, CurrentRefreshError::InvalidGroup { .. }))
        ));
    }
    let mut b = open(&journal, &bh, &bt, 20, "desk", 1, 1);
    drop(duplicate);
    initialize(&mut a, &ap);
    initialize(&mut b, &bp);
    RecordedCatchUp::refresh_group(&mut [(&mut a, 10), (&mut b, 20)]).unwrap();
    a.push(ah.series(), &event(&ap, 11, 2)).unwrap();
    assert!(a.push(bh.series(), &event(&ap, 11, 2)).is_err());
    assert!(matches!(
        RecordedCatchUp::refresh_group(&mut [(&mut b, 20), (&mut a, 11)]),
        Err((1, CurrentRefreshError::Pending { sequence: 11 }))
    ));
    assert_eq!(values(&a).0, 10);
    assert_eq!(values(&b).0, 20);
    a.push(ah.series(), &event(&ap, 11, 2)).unwrap();
    RecordedCatchUp::refresh_group(&mut [(&mut b, 20), (&mut a, 11)]).unwrap();
}
