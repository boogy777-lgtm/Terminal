//! Round 8 AT-51: synthetic handoff only, workspace Rust 1.100.1.
//! `cargo test -j 2 --locked --offline -p terminal-data --test data`
use std::{collections::BTreeMap, num::NonZeroUsize};
use terminal_data::{coverage::*, identity::*, provider::*, recovery::*, route::*};

fn label(s: &str) -> Label {
    Label::new(s).unwrap()
}
fn range(a: i64, b: i64) -> TimeRange {
    TimeRange::new(a, b).unwrap()
}
fn count(v: usize) -> NonZeroUsize {
    NonZeroUsize::new(v).unwrap()
}
fn request(provider: &str) -> HistoryRequest {
    let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", provider).unwrap();
    series.shape.calendar = Some(Versioned {
        id: label("equity-moscow"),
        version: 3,
    });
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.resolution = Resolution::Seconds(60.try_into().unwrap());
    HistoryRequest::new(
        series,
        StreamScope {
            connection: label(provider),
            stream: label("bars"),
            epoch: 7,
            mapping_version: 2,
        },
        range(0, 240),
        vec![range(0, 60), range(60, 120), range(180, 240)],
    )
    .unwrap()
}

fn candle(
    req: &HistoryRequest,
    start: i64,
    close: &str,
    rev: Option<u64>,
    known_at: i64,
    finality: Finality,
) -> Candle {
    Candle {
        slot: req.slot_at(start).unwrap(),
        values: Ohlcv {
            open: "100".parse().unwrap(),
            high: "200".parse().unwrap(),
            low: "50".parse().unwrap(),
            close: close.parse().unwrap(),
            volume: "10".parse().unwrap(),
        },
        finality,
        provenance: Provenance {
            scope: req.scope().clone(),
            native_id: label(&start.to_string()),
            native_revision: rev,
            observed_at: known_at,
            source_time: Some(start),
            source_end: None,
            freshness: Freshness::Historical,
        },
    }
}

fn bar(req: &HistoryRequest, start: i64) -> Candle {
    candle(req, start, "100", Some(1), 300, Finality::Final)
}

fn page(
    req: &HistoryRequest,
    cursor: Option<&str>,
    end: PageEnd,
    candles: Vec<Candle>,
) -> HistoryPage {
    HistoryPage {
        series: req.series().clone(),
        scope: req.scope().clone(),
        requested: req.range(),
        cursor: cursor.map(label),
        end,
        candles,
    }
}

struct JobStore {
    durable: Backfill,
    fail: bool,
    applies: usize,
}

impl BackfillStore for JobStore {
    type Error = &'static str;
    fn commit_ingested(&mut self, previous: &Backfill, next: &Backfill) -> Result<(), Self::Error> {
        assert_eq!(&self.durable, previous);
        if self.fail {
            Err("injected crash before commit")
        } else {
            self.durable = next.clone();
            Ok(())
        }
    }
    fn commit_applied(&mut self, previous: &Backfill, next: &Backfill) -> Result<(), Self::Error> {
        self.commit_ingested(previous, next)?;
        self.applies += 1;
        Ok(())
    }
}

fn job(req: &HistoryRequest) -> (Backfill, JobStore) {
    let job = Backfill::new(req.clone(), count(8), count(16));
    let store = JobStore {
        durable: job.clone(),
        fail: false,
        applies: 0,
    };
    (job, store)
}

fn covered(req: &HistoryRequest, bars: Vec<Candle>) -> Backfill {
    let (mut job, mut store) = job(req);
    job.ingest(
        &mut store,
        page(
            req,
            None,
            PageEnd::End(Terminator::UnpaginatedResponse),
            bars,
        ),
    )
    .unwrap();
    job
}

#[test]
fn coverage_requires_terminal_page_and_all_scheduled_slots_with_restart() {
    let req = request("p1");
    let (mut j, mut store) = job(&req);
    let first = page(
        &req,
        None,
        PageEnd::Next(label("1")),
        vec![bar(&req, 0), bar(&req, 60)],
    );
    store.fail = true;
    assert_eq!(
        j.ingest(&mut store, first.clone()),
        Err(CommitError::Store("injected crash before commit"))
    );
    assert_eq!(j.ingested_cursor(), 0);
    store.fail = false;
    assert!(j.ingest(&mut store, first.clone()).unwrap());
    assert_eq!(j.applied_cursor(), 0);
    assert!(j.coverage().verified_slots.is_empty());
    let mut restarted = Backfill::restore(
        req.clone(),
        count(8),
        count(16),
        [store.durable.last_page().unwrap().clone()],
        0,
    )
    .unwrap();
    assert_eq!(restarted, store.durable);
    assert!(!restarted.ingest(&mut store, first).unwrap());
    assert_eq!(
        restarted.ingest(
            &mut store,
            page(
                &req,
                Some("1"),
                PageEnd::Next(label("2")),
                vec![bar(&req, 60)]
            ),
        ),
        Err(CommitError::Evidence(CoverageError::NoPageProgress))
    );
    assert_eq!(
        restarted.ingest(
            &mut store,
            page(
                &req,
                Some("2"),
                PageEnd::End(Terminator::VerifiedCursor),
                vec![bar(&req, 180)]
            ),
        ),
        Err(CommitError::Evidence(CoverageError::WrongCursor))
    );
    let final_page = page(
        &req,
        Some("1"),
        PageEnd::End(Terminator::VerifiedCursor),
        vec![bar(&req, 180)],
    );
    assert!(restarted.ingest(&mut store, final_page).unwrap());
    assert!(restarted.coverage().complete());
    store.fail = true;
    assert!(matches!(
        restarted.apply(&mut store),
        Err(CommitError::Store(_))
    ));
    assert_eq!(restarted.applied_cursor(), 0);
    store.fail = false;
    assert!(restarted.apply(&mut store).unwrap());
    assert!(!restarted.apply(&mut store).unwrap());
    assert_eq!(store.applies, 1);
    assert_eq!(restarted.applied_cursor(), restarted.ingested_cursor());
}

#[test]
fn closed_day_and_late_correction_replay_match_an_uninterrupted_ema() {
    let mut series = request("p1").series().clone();
    series.shape.resolution = Resolution::Calendar(Versioned {
        id: label("day"),
        version: 1,
    });
    let scope = request("p1").scope().clone();
    let req = HistoryRequest::new(
        series,
        scope.clone(),
        range(0, 60 * 86400),
        (0..60).map(|d| range(d * 86400, (d + 1) * 86400)).collect(),
    )
    .unwrap();
    let mut recovered = CandleLedger::new(req.series().clone(), scope.clone());
    let mut reference = CandleLedger::new(req.series().clone(), scope);
    for day in 0..60 {
        let start = day * 86400;
        let original = candle(&req, start, "100", Some(1), start + 86400, Finality::Final);
        let baseline = if day == 58 {
            candle(&req, start, "120", Some(2), start + 86400, Finality::Final)
        } else {
            original.clone()
        };
        reference
            .record(req.series(), baseline, RevisionPolicy::NativeOnly)
            .unwrap();
        if day < 59 {
            recovered
                .record(req.series(), original, RevisionPolicy::NativeOnly)
                .unwrap();
        }
    }
    let replay = |history: Vec<&Candle>| {
        let bars = history
            .into_iter()
            .map(|bar| {
                let day = bar.slot.start() / 86400;
                let date = if day < 31 {
                    format!("2024-01-{:02}", day + 1)
                } else {
                    format!("2024-02-{:02}", day - 30)
                };
                let scaled = |v: Decimal| {
                    assert_eq!(v.scale(), 0);
                    i64::try_from(v.coefficient()).unwrap() * 10_000
                };
                terminal_domain::Bar {
                    date,
                    open: scaled(bar.values.open),
                    high: scaled(bar.values.high),
                    low: scaled(bar.values.low),
                    close: scaled(bar.values.close),
                    volume: i64::try_from(bar.values.volume.coefficient()).unwrap(),
                }
            })
            .collect();
        terminal_application::analyze(bars).unwrap()
    };
    let original_analysis = replay(recovered.latest().collect());
    assert_eq!(original_analysis.last().unwrap().ema50, Some(1_000_000.0));
    let start = 58 * 86400;
    let received_at = 60 * 86400;
    let correction = candle(&req, start, "120", Some(2), received_at, Finality::Final);
    let last = candle(
        &req,
        59 * 86400,
        "100",
        Some(1),
        received_at,
        Finality::Final,
    );
    assert_eq!(
        recovered.record(req.series(), correction, RevisionPolicy::NativeOnly),
        Ok(RevisionEffect::ReplayFrom(start))
    );
    assert_eq!(
        recovered.record(req.series(), last, RevisionPolicy::NativeOnly),
        Ok(RevisionEffect::Inserted)
    );
    assert_eq!(
        replay(recovered.latest().collect()),
        replay(reference.latest().collect())
    );
    assert_eq!(
        replay(recovered.as_of(received_at - 1).collect()),
        original_analysis
    );
}

#[test]
fn successful_partial_reply_and_unverified_terminal_never_cover_holes() {
    let req = request("p1");
    let partial = covered(&req, vec![bar(&req, 0), bar(&req, 180)]);
    assert_eq!(
        partial.coverage().gaps,
        vec![(range(60, 120), GapKind::MissingBar)]
    );
    assert_eq!(
        recovery_ranges(&req, &[partial.coverage()], None, None),
        vec![range(60, 120)]
    );
    assert_eq!(
        recovery_ranges(&req, &[partial.coverage()], Some(230), Some(0)),
        vec![range(0, 120), range(180, 240)]
    );
    let (mut j, mut store) = job(&req);
    j.ingest(
        &mut store,
        page(
            &req,
            None,
            PageEnd::Unknown,
            vec![bar(&req, 0), bar(&req, 60), bar(&req, 180)],
        ),
    )
    .unwrap();
    assert!(j.coverage().gaps.is_empty());
    assert!(!j.coverage().complete());
    assert_eq!(
        j.apply(&mut store),
        Err(CommitError::Evidence(CoverageError::InvalidAppliedCursor))
    );
}

fn binding(request: &HistoryRequest) -> Binding {
    Binding {
        series: request.series().clone(),
        connection: request.scope().connection.clone(),
    }
}

fn capability(req: &HistoryRequest, op: Operation, freshness: Freshness) -> CapabilitySnapshot {
    CapabilitySnapshot {
        series: req.series().clone(),
        connection: req.scope().connection.clone(),
        checked_at: 300,
        capabilities: vec![Capability {
            operation: op,
            freshness,
            entitlement: Entitlement::Granted,
            storage: Entitlement::Unknown,
            available_range: Some(req.range()),
            basis: label("fixture"),
        }],
    }
}

#[test]
fn source_change_requires_exact_overlap_preserves_lineage_and_never_uses_delayed_as_realtime() {
    let a = request("p1");
    let b = request("p2");
    let route = DataRoute {
        name: label("candles"),
        composition: Versioned {
            id: label("sber-composed"),
            version: 4,
        },
        metadata: None,
        history: binding(&a),
        current: binding(&a),
        context: None,
        require_realtime: true,
    };
    let a_bars = covered(&a, vec![bar(&a, 0), bar(&a, 60)]);
    let b_ok = covered(
        &b,
        vec![
            candle(&b, 0, "100", Some(339), 304, Finality::Final),
            bar(&b, 60),
        ],
    );
    let b_gap = covered(&b, vec![bar(&b, 0)]);
    let b_bad = covered(
        &b,
        vec![
            bar(&b, 0),
            candle(&b, 60, "105", Some(2), 304, Finality::Final),
        ],
    );
    let overlap = range(0, 120);
    let a_live = capability(&a, Operation::Push, Freshness::Realtime);
    let b_live = capability(&b, Operation::Poll, Freshness::Realtime);
    let b_delayed = capability(&b, Operation::Poll, Freshness::Delayed { seconds: 900 });
    let mut active = RoutedSeries::activate(route, &a_live, &a_bars, &a_bars, overlap).unwrap();
    let output_identity = active.route().output_series();
    let change = |replacement, capability| CurrentReplacement {
        previous: &a_bars,
        replacement,
        capability,
        overlap,
        reason: label("maintenance"),
        changed_at: 330,
    };
    assert_eq!(
        active.replace_current(binding(&b), change(&b_gap, &b_live)),
        Err(RouteError::OverlapGap { at: 60 })
    );
    assert_eq!(
        active.replace_current(binding(&b), change(&b_bad, &b_live)),
        Err(RouteError::SourceConflict { at: 60 })
    );
    assert_eq!(
        active.replace_current(binding(&b), change(&b_ok, &b_delayed)),
        Err(RouteError::RealtimeRequired)
    );
    assert_eq!(active.epoch(), 0);
    let transition = active
        .replace_current(binding(&b), change(&b_ok, &b_live))
        .unwrap();
    assert!(transition.requires_rewarm);
    assert!(!transition.overlap.event_barrier_verified);
    assert_eq!(
        (&transition.from.series, &transition.to.series),
        (a.series(), b.series())
    );
    assert_eq!(active.epoch(), 1);
    assert_eq!(active.route().output_series(), output_identity);
}

#[test]
fn correction_replay_keeps_first_availability_and_corrects_final_only_once() {
    let req = request("p1");
    let mut ledger = CandleLedger::new(req.series().clone(), req.scope().clone());
    let open = candle(&req, 0, "115", Some(1), 10, Finality::Provisional);
    let close = candle(&req, 0, "117", Some(2), 350, Finality::Final);
    let correction = candle(&req, 0, "112", Some(3), 500, Finality::Final);
    assert_eq!(
        ledger.record(req.series(), open, RevisionPolicy::NativeOnly),
        Ok(RevisionEffect::Inserted)
    );
    assert_eq!(
        ledger.record(req.series(), close.clone(), RevisionPolicy::NativeOnly),
        Ok(RevisionEffect::ReplayFrom(0))
    );
    assert_eq!(
        ledger.record(req.series(), close.clone(), RevisionPolicy::NativeOnly),
        Ok(RevisionEffect::Duplicate)
    );
    assert_eq!(
        ledger.record(req.series(), correction.clone(), RevisionPolicy::NativeOnly),
        Ok(RevisionEffect::ReplayFrom(0))
    );
    assert_eq!(ledger.latest().next(), Some(&correction));
    assert_eq!(ledger.as_of(499).next(), Some(&close));
    let old = covered(&req, vec![close]);
    let new = covered(&req, vec![correction]);
    assert_eq!(
        compare_overlap(&old, &new, range(0, 60)),
        Err(RouteError::CorrectionRequired { at: 0 })
    );
    let checkpoint = |time| Checkpoint {
        state_key: label("owner/config/plan/model"),
        series: req.series().clone(),
        route_epoch: 7,
        applied_through: time,
    };
    let cps = [checkpoint(-60), checkpoint(0), checkpoint(120)];
    assert_eq!(
        checkpoint_before(&cps, &cps[0].state_key, req.series(), 7, 0),
        Some(&cps[0])
    );
    assert_eq!(
        checkpoint_before(&cps, &cps[0].state_key, req.series(), 8, 0),
        None
    );
}

#[test]
fn authoritative_refetch_can_legitimately_revert_an_earlier_value() {
    let req = request("p1");
    let mut ledger = CandleLedger::new(req.series().clone(), req.scope().clone());
    let mut record = |close, at| {
        ledger.record(
            req.series(),
            candle(&req, 0, close, None, at, Finality::Final),
            RevisionPolicy::AuthoritativeRefetch,
        )
    };
    assert_eq!(record("100", 100), Ok(RevisionEffect::Inserted));
    assert_eq!(record("110", 200), Ok(RevisionEffect::ReplayFrom(0)));
    assert_eq!(record("110", 300), Ok(RevisionEffect::Duplicate));
    assert_eq!(record("100", 250), Ok(RevisionEffect::Older));
    assert_eq!(record("100", 310), Ok(RevisionEffect::ReplayFrom(0)));
}

#[test]
fn vector_barrier_detects_gap_tail_and_conflicting_duplicates() {
    let a = request("p1");
    let b = request("p2");
    let vector = BTreeMap::from([
        (
            a.scope().clone(),
            BarrierPosition {
                covered_through: 5,
                through: 7,
            },
        ),
        (
            b.scope().clone(),
            BarrierPosition {
                covered_through: 5,
                through: 6,
            },
        ),
    ]);
    let fill = |r: &HistoryRequest, start, sequence| BufferedCandle {
        candle: bar(r, start),
        sequence,
    };
    let events = vec![
        fill(&a, 60, 7),
        fill(&a, 0, 6),
        fill(&a, 0, 6),
        fill(&b, 0, 6),
    ];
    assert_eq!(
        drain_barrier(&vector, &events[1..]),
        Err(BarrierError::SequenceGap {
            scope: a.scope().clone(),
            missing: 7
        })
    );
    assert_eq!(drain_barrier(&vector, &events).unwrap().len(), 3);
    let mut conflict = events;
    conflict.push(fill(&b, 60, 6));
    assert_eq!(
        drain_barrier(&vector, &conflict),
        Err(BarrierError::ConflictingSequence)
    );
}

fn tail_request(history: &HistoryRequest, scope: StreamScope) -> HistoryRequest {
    HistoryRequest::new(
        history.series().clone(),
        scope,
        range(180, 420),
        (180..420)
            .step_by(60)
            .map(|start| range(start, start + 60))
            .collect(),
    )
    .unwrap()
}

#[test]
fn two_page_backfill_catches_up_atomically_to_the_documented_head() {
    let req = request("p1");
    let tail = tail_request(&req, req.scope().clone());
    let (mut history, mut store) = job(&req);
    history
        .ingest(
            &mut store,
            page(
                &req,
                None,
                PageEnd::Next(label("next")),
                vec![bar(&req, 0), bar(&req, 60)],
            ),
        )
        .unwrap();

    // Arrive between the two pages, out of sequence, with a just-closed bar
    // correcting the last history page and one later event beyond the agreed head.
    let event = |sequence, start, close, revision, observed_at| BufferedCandle {
        sequence,
        candle: candle(
            &tail,
            start,
            close,
            Some(revision),
            observed_at,
            Finality::Final,
        ),
    };
    let middle = event(7, 240, "130", 1, 410);
    let first = event(6, 180, "120", 2, 400);
    let last = event(8, 300, "140", 1, 420);
    let newer = event(9, 360, "150", 1, 430);
    let repeat = event(6, 180, "120", 2, 440);
    let buffer = [
        last.clone(),
        repeat,
        newer.clone(),
        middle.clone(),
        first.clone(),
    ];
    let position = BarrierPosition {
        covered_through: 5,
        through: 8,
    };
    let handoff = |ledger: &mut CandleLedger, history: &Backfill, buffer: &[BufferedCandle]| {
        ledger.handoff(
            history,
            Handoff::DocumentedBarrier {
                scope: req.scope(),
                position,
                buffer,
            },
        )
    };
    let mut ledger = CandleLedger::new(req.series().clone(), req.scope().clone());
    let old = bar(&req, 0);
    ledger
        .record(req.series(), old.clone(), RevisionPolicy::NativeOnly)
        .unwrap();
    assert_eq!(
        handoff(&mut ledger, &history, &buffer),
        Err(HandoffError::UnverifiedBackfill)
    );
    history
        .ingest(
            &mut store,
            page(
                &req,
                Some("next"),
                PageEnd::End(Terminator::VerifiedCursor),
                vec![bar(&req, 180)],
            ),
        )
        .unwrap();
    assert_eq!(history.ingested_cursor(), 2);

    for missing in [7, 8] {
        let incomplete: Vec<_> = buffer
            .iter()
            .filter(|event| event.sequence != missing)
            .cloned()
            .collect();
        assert_eq!(
            handoff(&mut ledger, &history, &incomplete),
            Err(HandoffError::Barrier(BarrierError::SequenceGap {
                scope: req.scope().clone(),
                missing
            }))
        );
        assert!(ledger.latest().eq([&old]));
    }

    let mut wrong_epoch = buffer.clone();
    wrong_epoch[3].candle.provenance.scope.epoch += 1;
    assert_eq!(
        handoff(&mut ledger, &history, &wrong_epoch),
        Err(HandoffError::Barrier(BarrierError::ScopeNotInBarrier))
    );
    assert!(ledger.latest().eq([&old]));

    // Same sequence with different content, then a different sequence with
    // an invalid same-revision overwrite. Neither may publish partial catch-up.
    let mut conflicting = buffer.to_vec();
    conflicting.push(event(7, 240, "131", 1, 410));
    assert_eq!(
        handoff(&mut ledger, &history, &conflicting),
        Err(HandoffError::Barrier(BarrierError::ConflictingSequence))
    );
    let mut conflicting = buffer.to_vec();
    let mut differently_stamped = first.clone();
    differently_stamped.candle.provenance.freshness = Freshness::Delayed { seconds: 900 };
    conflicting.push(differently_stamped);
    assert_eq!(
        handoff(&mut ledger, &history, &conflicting),
        Err(HandoffError::Barrier(BarrierError::ConflictingSequence))
    );
    let mut conflicting = buffer.clone();
    conflicting[0] = event(8, 240, "131", 1, 420);
    assert_eq!(
        handoff(&mut ledger, &history, &conflicting),
        Err(HandoffError::Revision(RevisionError::ConflictingRevision))
    );
    assert!(ledger.latest().eq([&old]));
    assert!(ledger.as_of(i64::MAX).eq([&old]));

    let mut continuous = CandleLedger::new(req.series().clone(), req.scope().clone());
    for row in history
        .candles()
        .cloned()
        .chain([first.candle, middle.candle, last.candle])
    {
        continuous
            .record(req.series(), row, RevisionPolicy::NativeOnly)
            .unwrap();
    }
    for _ in 0..2 {
        assert_eq!(
            handoff(&mut ledger, &history, &buffer),
            Ok(HandoffQuality::VerifiedBarrier(position))
        );
        assert!(ledger.latest().eq(continuous.latest()));
        for at in [300, 400, 410, 420, i64::MAX] {
            assert!(ledger.as_of(at).eq(continuous.as_of(at)), "as of {at}");
        }
    }
    assert_eq!(buffer[2], newer);
    assert_eq!(ledger.latest().count(), 5);
    assert_eq!(
        history.applied_cursor(),
        0,
        "ledger handoff is not a durable cursor commit"
    );
}

#[test]
fn resync_checks_overlap_and_partition_without_claiming_event_coverage() {
    let req = request("p1");
    let history = covered(
        &req,
        req.slots()
            .iter()
            .map(|slot| bar(&req, slot.start()))
            .collect(),
    );
    let tail = tail_request(&req, req.scope().clone());
    let complete = |tail: &HistoryRequest| {
        covered(
            tail,
            tail.slots()
                .iter()
                .map(|slot| bar(tail, slot.start()))
                .collect(),
        )
    };
    let current = complete(&tail);
    let mut ledger = CandleLedger::new(req.series().clone(), req.scope().clone());
    let overlap = range(180, 240);
    let handoff = |ledger: &mut CandleLedger, current: &Backfill| {
        ledger.handoff(
            &history,
            Handoff::OverlapResync {
                current,
                range: overlap,
            },
        )
    };
    let mut scope = req.scope().clone();
    scope.connection = label("different");
    let unrelated = complete(&tail_request(&req, scope));
    assert_eq!(
        handoff(&mut ledger, &unrelated),
        Err(HandoffError::WrongPartition)
    );
    let mut divergent: Vec<_> = current.candles().cloned().collect();
    divergent[0].values.close = "101".parse().unwrap();
    assert_eq!(
        handoff(&mut ledger, &covered(&tail, divergent)),
        Err(HandoffError::Overlap(RouteError::SourceConflict {
            at: 180
        }))
    );
    assert_eq!(ledger.latest().count(), 0);
    assert_eq!(
        handoff(&mut ledger, &current),
        Ok(HandoffQuality::OverlapOnly(Overlap {
            range: overlap,
            bars: 1,
            event_barrier_verified: false
        }))
    );
    assert_eq!(ledger.latest().count(), 6);
}

#[test]
fn optional_oi_and_book_do_not_block_bars_or_make_tick_volume_exchange_volume() {
    let r = request("p1");
    let caps = capability(&r, Operation::History, Freshness::Historical);
    let mut ema = InputRequirement {
        shape: r.series().shape.clone(),
        operation: Operation::History,
        history: Some(r.range()),
        warmup_bars: 200,
        required: true,
        require_realtime: false,
    };
    assert_eq!(ema.assess(&caps, 60, false), InputStatus::WarmingUp);
    assert_eq!(ema.assess(&caps, 60, true), InputStatus::Ready);
    assert_eq!(ema.assess(&caps, 205, false), InputStatus::Ready);
    for channel in [Channel::OpenInterest, Channel::OrderBook] {
        let mut block = ema.clone();
        block.required = false;
        block.shape.channel = channel;
        assert_eq!(block.assess(&caps, 205, false), InputStatus::Unsupported);
    }
    ema.shape.quantity_unit = QuantityUnit::TickVolume;
    assert_eq!(ema.assess(&caps, 205, false), InputStatus::Unsupported);
}
