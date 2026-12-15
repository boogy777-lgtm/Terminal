use std::{cell::Cell, collections::VecDeque, rc::Rc};
use terminal_provider_tradingview::{
    reconnect::{
        Bar, Budget, Clock, Controller, Envelope, OfflineTransport, Page, RecoveryLimits, Request,
        Response, Session, Stop, TransportError, TransportPoll,
    },
    Finality, Range,
};

fn range(start: i64) -> Range {
    Range {
        start,
        end: start + 10,
    }
}

fn bar(start: i64) -> Bar {
    Bar {
        slot: range(start),
        exchange_time: None,
        open: Some(10.0),
        high: Some(12.0),
        low: Some(9.0),
        close: Some(11.0),
        volume: Some(0.0),
        finality: Finality::Final,
    }
}

fn limits() -> RecoveryLimits {
    RecoveryLimits {
        sessions: 2,
        subscriptions: 3,
        slots: 3,
        label_bytes: 32,
        frame_bytes: 100,
        decoded_bytes: 200,
        rows_per_page: 3,
        pages: 4,
        polls: 12,
    }
}

#[derive(Clone)]
struct TestClock(Rc<Cell<u64>>);

impl Clock for TestClock {
    fn now(&self) -> u64 {
        self.0.get()
    }
}

struct FakeTransport {
    script: VecDeque<TransportPoll>,
    calls: Vec<Request>,
    budgets: Vec<Budget>,
    clock: TestClock,
    elapsed: u64,
}

impl OfflineTransport for FakeTransport {
    fn poll(&mut self, request: &Request, budget: Budget) -> TransportPoll {
        self.calls.push(request.clone());
        self.budgets.push(budget);
        self.clock.0.set(self.clock.now() + self.elapsed);
        self.script.pop_front().unwrap_or(TransportPoll::Pending)
    }
}

fn fake(script: Vec<TransportPoll>) -> FakeTransport {
    FakeTransport {
        script: script.into(),
        calls: vec![],
        budgets: vec![],
        clock: TestClock(Rc::new(Cell::new(0))),
        elapsed: 0,
    }
}

fn ready(response: Response) -> TransportPoll {
    TransportPoll::Ready(Ok(Envelope {
        frame_bytes: 10,
        decoded_bytes: 20,
        response,
    }))
}

fn page(rows: Vec<Bar>, continuation: Option<&str>, exhausted: bool) -> TransportPoll {
    ready(Response::History(Page {
        rows,
        continuation: continuation.map(str::to_owned),
        exhausted,
    }))
}

fn controller(sessions: Vec<Session>, known: Vec<Bar>, limits: RecoveryLimits) -> Controller {
    Controller::new(
        Range { start: 0, end: 30 },
        vec![range(0), range(10), range(20)],
        sessions,
        known,
        100,
        limits,
    )
    .unwrap()
}

fn step(controller: &mut Controller, transport: &mut FakeTransport) {
    let clock = transport.clock.clone();
    controller.step(transport, &clock);
}

#[test]
fn at_89_controller_reopens_sessions_resubscribes_and_consumes_continued_backfill() {
    let sessions = vec![
        Session {
            id: "s1".into(),
            subscriptions: vec!["quotes".into(), "history".into()],
        },
        Session {
            id: "s2".into(),
            subscriptions: vec!["quotes".into()],
        },
    ];
    let mut provisional = bar(10);
    provisional.finality = Finality::Provisional;
    provisional.volume = None;
    let mut final_bar = bar(10);
    final_bar.exchange_time = Some(15);
    let mut transport = fake(vec![
        ready(Response::Opened),
        ready(Response::Subscribed),
        ready(Response::Subscribed),
        ready(Response::Opened),
        ready(Response::Subscribed),
        TransportPoll::Pending,
        page(vec![bar(0), provisional], Some("next"), false),
        page(vec![bar(0), final_bar.clone(), bar(20)], None, true),
    ]);
    let mut recovery = controller(sessions, vec![bar(0)], limits());
    for _ in 0..7 {
        step(&mut recovery, &mut transport);
    }
    let intermediate = recovery.report();
    assert!(intermediate.partial);
    assert_eq!(intermediate.continuation.as_deref(), Some("next"));
    assert_eq!(intermediate.gaps, vec![range(10), range(20)]);
    step(&mut recovery, &mut transport);
    let report = recovery.report();
    assert_eq!(report.stop, Some(Stop::Complete));
    assert!(!report.partial);
    assert_eq!(report.covered, vec![range(0), range(10), range(20)]);
    assert_eq!(report.rows.len(), 3);
    assert_eq!(report.rows[0].exchange_time, None);
    assert_eq!(report.rows[1], final_bar);
    assert_eq!(report.rows[2].volume, Some(0.0));
    assert_eq!(
        transport.calls[0],
        Request::Open {
            session: "s1".into()
        }
    );
    assert_eq!(
        transport.calls[1],
        Request::Subscribe {
            session: "s1".into(),
            subscription: "quotes".into()
        }
    );
    assert_eq!(
        transport.calls[3],
        Request::Open {
            session: "s2".into()
        }
    );
    assert_eq!(
        transport.calls[4],
        Request::Subscribe {
            session: "s2".into(),
            subscription: "quotes".into()
        }
    );
    assert_eq!(
        transport.calls[5],
        Request::History {
            slots: vec![range(10), range(20)],
            cursor: None
        }
    );
    assert_eq!(transport.calls[6], transport.calls[5]);
    assert_eq!(
        transport.calls[7],
        Request::History {
            slots: vec![range(10), range(20)],
            cursor: Some("next".into())
        }
    );
    assert!(transport.budgets.iter().all(|budget| budget.deadline == 100
        && budget.rows == 3
        && budget.frame_bytes == 100
        && budget.decoded_bytes == 200));
}

#[test]
fn at_89_exhausted_does_not_cover_missing_fields_or_missing_rows() {
    let mut unknown = bar(0);
    unknown.volume = None;
    let mut transport = fake(vec![page(vec![unknown.clone(), bar(10)], None, true)]);
    let mut recovery = controller(vec![], vec![], limits());
    step(&mut recovery, &mut transport);
    let report = recovery.report();
    assert_eq!(report.stop, Some(Stop::ExhaustedWithGaps));
    assert!(report.partial);
    assert_eq!(report.gaps, vec![range(0), range(20)]);
    assert_eq!(report.rows[0], unknown);
    assert_eq!(report.covered, vec![range(10)]);
}

#[test]
fn at_89_conflicting_ohlcv_replay_rejects_whole_page() {
    let mut conflict = bar(0);
    conflict.close = Some(10.5);
    let mut transport = fake(vec![page(vec![bar(10), conflict], None, true)]);
    let mut recovery = controller(vec![], vec![bar(0)], limits());
    step(&mut recovery, &mut transport);
    let report = recovery.report();
    assert_eq!(report.stop, Some(Stop::Conflict));
    assert_eq!(report.rows, vec![bar(0)]);
    assert_eq!(report.gaps, vec![range(10), range(20)]);
}

#[test]
fn at_89_backfill_enriches_unknown_final_values_without_overwriting_known_values() {
    let mut existing = bar(0);
    existing.volume = None;
    let mut incomplete = bar(10);
    incomplete.exchange_time = Some(15);
    incomplete.close = None;
    let more = bar(10);
    let mut transport = fake(vec![page(vec![bar(0), more, bar(20)], None, true)]);
    let mut recovery = controller(vec![], vec![existing, incomplete], limits());
    step(&mut recovery, &mut transport);
    let result = recovery.report();
    assert_eq!(result.stop, Some(Stop::Complete));
    assert_eq!(result.rows.len(), 3);
    assert_eq!(result.rows[0].volume, Some(0.0));
    assert_eq!(result.rows[1].exchange_time, Some(15));
    assert_eq!(result.rows[1].close, Some(11.0));
}

#[test]
fn at_89_deadline_includes_transport_poll_and_backpressure_is_bounded() {
    let mut transport = fake(vec![page(vec![bar(0)], Some("next"), false)]);
    transport.elapsed = 100;
    let mut recovery = controller(vec![], vec![], limits());
    step(&mut recovery, &mut transport);
    assert_eq!(recovery.report().stop, Some(Stop::Timeout));
    assert!(recovery.report().rows.is_empty());

    let mut bounded = limits();
    bounded.polls = 2;
    let mut transport = fake(vec![]);
    let mut recovery = controller(vec![], vec![], bounded);
    step(&mut recovery, &mut transport);
    step(&mut recovery, &mut transport);
    step(&mut recovery, &mut transport);
    assert_eq!(transport.calls.len(), 2);
    assert_eq!(recovery.report().stop, Some(Stop::Limit));
    assert!(recovery.report().partial);
}

#[test]
fn at_89_quota_and_closed_preserve_observed_coverage_and_continuation() {
    for (error, stop) in [
        (TransportError::Quota, Stop::Quota),
        (TransportError::Closed, Stop::Closed),
    ] {
        let mut transport = fake(vec![
            page(vec![bar(0)], Some("resume"), false),
            TransportPoll::Ready(Err(error)),
        ]);
        let mut recovery = controller(vec![], vec![], limits());
        step(&mut recovery, &mut transport);
        step(&mut recovery, &mut transport);
        let result = recovery.report();
        assert_eq!(result.stop, Some(stop));
        assert_eq!(result.continuation.as_deref(), Some("resume"));
        assert_eq!(result.covered, vec![range(0)]);
        assert_eq!(result.gaps, vec![range(10), range(20)]);
        assert!(result.partial);
    }
}

#[test]
fn tv_04_rejects_cycles_malformed_exhaustion_and_oversized_batches() {
    let mut transport = fake(vec![
        page(vec![bar(0)], Some("same"), false),
        page(vec![bar(10)], Some("same"), false),
    ]);
    let mut recovery = controller(vec![], vec![], limits());
    step(&mut recovery, &mut transport);
    step(&mut recovery, &mut transport);
    assert_eq!(recovery.report().stop, Some(Stop::Protocol));
    assert_eq!(recovery.report().rows, vec![bar(0)]);

    for invalid in [page(vec![], None, false), page(vec![], Some("x"), true)] {
        let mut transport = fake(vec![invalid]);
        let mut recovery = controller(vec![], vec![], limits());
        step(&mut recovery, &mut transport);
        assert_eq!(recovery.report().stop, Some(Stop::Protocol));
    }

    let mut small = limits();
    small.rows_per_page = 1;
    let mut transport = fake(vec![page(vec![bar(0), bar(10)], None, true)]);
    let mut recovery = controller(vec![], vec![], small);
    step(&mut recovery, &mut transport);
    assert_eq!(recovery.report().stop, Some(Stop::Limit));
    assert!(recovery.report().rows.is_empty());
}

#[test]
fn tv_04_bounds_frames_decoded_pages_and_invalid_clock() {
    for (frame_bytes, decoded_bytes) in [(101, 20), (10, 201)] {
        let response = TransportPoll::Ready(Ok(Envelope {
            frame_bytes,
            decoded_bytes,
            response: Response::History(Page {
                rows: vec![bar(0)],
                continuation: None,
                exhausted: true,
            }),
        }));
        let mut transport = fake(vec![response]);
        let mut recovery = controller(vec![], vec![], limits());
        step(&mut recovery, &mut transport);
        assert_eq!(recovery.report().stop, Some(Stop::Limit));
        assert!(recovery.report().rows.is_empty());
    }
    let mut bounded = limits();
    bounded.pages = 1;
    let mut transport = fake(vec![page(vec![bar(0)], Some("next"), false)]);
    let mut recovery = controller(vec![], vec![], bounded);
    step(&mut recovery, &mut transport);
    step(&mut recovery, &mut transport);
    assert_eq!(recovery.report().stop, Some(Stop::Limit));
    assert_eq!(recovery.report().continuation.as_deref(), Some("next"));

    let mut transport = fake(vec![]);
    let mut recovery = controller(vec![], vec![], limits());
    transport.clock.0.set(20);
    step(&mut recovery, &mut transport);
    transport.clock.0.set(19);
    step(&mut recovery, &mut transport);
    assert_eq!(recovery.report().stop, Some(Stop::InvalidClock));
    assert_eq!(transport.calls.len(), 1);
}
