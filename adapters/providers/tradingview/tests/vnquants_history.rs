#![cfg(feature = "vnquants")]

// Guard: TV-HISTORY, round 16; tradingview-rs 0.4.5, Windows/Rust; no network.
// Reproduce: cargo test -p terminal-provider-tradingview --features vnquants --test vnquants_history
use std::collections::VecDeque;
use terminal_provider_tradingview::{
    reconnect::{
        Budget, Clock, Controller, Envelope, OfflineTransport, Page, RecoveryLimits, Request,
        Response, Stop, TransportPoll,
    },
    vnquants::{history_rows, DataPoint},
    Error, Finality, Range,
};
use tv_vnquants::{historical::state::HistoricalState, OHLCV};

fn slot(start: i64) -> Range {
    Range {
        start,
        end: start + 10,
    }
}

fn point(timestamp: i64, close: f64, volume: Option<f64>) -> DataPoint {
    let mut value = vec![timestamp as f64, 10.0, 12.0, 9.0, close];
    value.extend(volume);
    DataPoint {
        index: timestamp,
        value,
    }
}

fn budget() -> Budget {
    Budget {
        deadline: 100,
        frame_bytes: 100,
        decoded_bytes: 200,
        rows: 3,
    }
}

fn sdk_finalize(pages: &[&[DataPoint]]) -> Vec<tv_vnquants::DataPoint> {
    let mut state = HistoricalState::new();
    for page in pages {
        state.record_points(page.to_vec(), page.len());
    }
    state.finalize()
}

#[test]
fn sdk_finalize_discards_conflicting_close_but_adapter_preserves_both() {
    let a = point(0, 10.0, None);
    let mut b = point(0, 11.0, Some(0.0));
    b.index = 123;
    let raw = vec![a.clone(), b.clone()];
    let sdk = sdk_finalize(&[&raw[..1], &raw[1..]]);
    assert_eq!(sdk.len(), 1);
    assert_eq!(sdk[0].close(), 10.0);
    let rows = history_rows(&raw, &[slot(0)], budget()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter().map(|r| r.close).collect::<Vec<_>>(),
        vec![Some(10.0), Some(11.0)]
    );
    assert_eq!(
        rows.iter().map(|r| r.volume).collect::<Vec<_>>(),
        vec![None, Some(0.0)]
    );
    assert!(rows
        .iter()
        .all(|r| r.exchange_time.is_none() && r.finality == Finality::Unknown));
}

#[test]
fn sdk_accessors_distinguish_absence_and_zero_only_with_raw_shape() {
    let absent = point(0, 10.0, None);
    let zero = point(10, 10.0, Some(0.0));
    let sdk = sdk_finalize(&[&[absent.clone(), zero.clone()]]);
    assert!(sdk[0].volume().is_nan());
    assert_eq!(sdk[1].volume(), 0.0);
    let rows = history_rows(&[absent, zero], &[slot(0), slot(10)], budget()).unwrap();
    assert_eq!((rows[0].volume, rows[1].volume), (None, Some(0.0)));
    assert_eq!(rows[0].slot, slot(0));
    assert_eq!(rows[1].slot, slot(10));
}

#[test]
fn strict_shape_time_ohlcv_slots_and_budget() {
    assert!(history_rows(&[], &[], budget()).unwrap().is_empty());
    assert_eq!(
        history_rows(&vec![point(0, 10.0, None); 4], &[slot(0)], budget()),
        Err(Error::Bounds)
    );
    let good = point(0, 10.0, Some(0.0));
    let mut bad = Vec::new();
    for len in [0, 4, 7] {
        let mut p = good.clone();
        p.value.resize(len, 1.0);
        bad.push(p);
    }
    for (field, value) in [
        (0, f64::NAN),
        (0, f64::INFINITY),
        (0, 0.5),
        (0, 9_007_199_254_740_992.0),
        (0, -9_007_199_254_740_992.0),
        (0, 1.0),
        (1, 0.0),
        (1, 13.0),
        (2, f64::INFINITY),
        (2, 8.0),
        (3, 13.0),
        (4, f64::NAN),
        (4, 13.0),
        (5, -1.0),
        (5, f64::INFINITY),
        (5, f64::NAN),
    ] {
        let mut p = good.clone();
        p.value[field] = value;
        bad.push(p);
    }
    for p in bad {
        assert!(
            history_rows(std::slice::from_ref(&p), &[slot(0)], budget()).is_err(),
            "{p:?}"
        );
    }
    for slots in [
        vec![Range { start: 0, end: 0 }],
        vec![slot(10), slot(0)],
        vec![slot(0), slot(5)],
    ] {
        assert!(history_rows(&[], &slots, budget()).is_err(), "{slots:?}");
    }
    let edge = 9_007_199_254_740_991_i64;
    for t in [-edge, edge] {
        assert_eq!(
            history_rows(&[point(t, 10.0, None)], &[slot(t)], budget()).unwrap()[0].slot,
            slot(t)
        );
    }
}

struct TestClock;
impl Clock for TestClock {
    fn now(&self) -> u64 {
        0
    }
}

struct Script(VecDeque<(Option<&'static str>, Vec<DataPoint>, Option<&'static str>)>);
impl OfflineTransport for Script {
    fn poll(&mut self, request: &Request, b: Budget) -> TransportPoll {
        let (expected_cursor, points, next) = self.0.pop_front().expect("unexpected poll");
        let Request::History { slots, cursor } = request else {
            panic!("unexpected request: {request:?}")
        };
        assert_eq!(slots, &[slot(0), slot(10)]);
        assert_eq!(cursor.as_deref(), expected_cursor);
        assert_eq!(
            (b.deadline, b.frame_bytes, b.decoded_bytes, b.rows),
            (100, 100, 200, 3)
        );
        let rows = history_rows(&points, slots, b).unwrap();
        TransportPoll::Ready(Ok(Envelope {
            frame_bytes: 10,
            decoded_bytes: 20,
            response: Response::History(Page {
                rows,
                continuation: next.map(str::to_owned),
                exhausted: next.is_none(),
            }),
        }))
    }
}

fn controller() -> Controller {
    Controller::new(
        Range { start: 0, end: 20 },
        vec![slot(0), slot(10)],
        vec![],
        vec![],
        100,
        RecoveryLimits {
            sessions: 0,
            subscriptions: 0,
            slots: 2,
            label_bytes: 16,
            frame_bytes: 100,
            decoded_bytes: 200,
            rows_per_page: 3,
            pages: 2,
            polls: 2,
        },
    )
    .unwrap()
}

#[test]
fn conflict_on_later_page_rolls_back_the_whole_page() {
    let first = point(0, 10.0, Some(0.0));
    let fresh = point(10, 10.0, None);
    let changed = point(0, 11.0, Some(0.0));
    let second = [fresh, changed];
    let sdk = sdk_finalize(&[std::slice::from_ref(&first), &second]);
    assert_eq!(sdk.len(), 2);
    assert_eq!(sdk[0].close(), 10.0);
    let mut transport = Script(
        vec![
            (None, vec![first], Some("next")),
            (Some("next"), Vec::from(second), None),
        ]
        .into(),
    );
    let mut c = controller();
    c.step(&mut transport, &TestClock);
    let before = c.report();
    assert_eq!(before.rows.len(), 1);
    assert_eq!(before.continuation.as_deref(), Some("next"));
    c.step(&mut transport, &TestClock);
    let after = c.report();
    assert_eq!(after.stop, Some(Stop::Conflict));
    assert_eq!(after.rows, before.rows);
    assert_eq!(after.gaps, before.gaps);
    assert_eq!(after.continuation, before.continuation);
    assert!(after.partial);
    assert!(transport.0.is_empty());
}

#[test]
fn conflicting_duplicates_within_page_commit_nothing() {
    let mut transport = Script(
        vec![(
            None,
            vec![
                point(10, 10.0, None),
                point(0, 10.0, None),
                point(0, 11.0, None),
            ],
            None,
        )]
        .into(),
    );
    let mut c = controller();
    c.step(&mut transport, &TestClock);
    let r = c.report();
    assert_eq!(r.stop, Some(Stop::Conflict));
    assert!(r.rows.is_empty());
    assert_eq!(r.gaps, vec![slot(0), slot(10)]);
    assert!(r.partial);
}

#[test]
fn nonempty_unknown_finality_is_exhausted_with_gaps() {
    let mut transport = Script(vec![(None, vec![point(0, 10.0, Some(0.0))], None)].into());
    let mut c = controller();
    c.step(&mut transport, &TestClock);
    let r = c.report();
    assert_eq!(r.stop, Some(Stop::ExhaustedWithGaps));
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0].finality, Finality::Unknown);
    assert!(r.covered.is_empty());
    assert_eq!(r.gaps, vec![slot(0), slot(10)]);
    assert!(r.partial);
}
