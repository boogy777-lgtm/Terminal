use terminal_application::{
    analyze_v2,
    frames::{
        Barrier, Candle, CandleError, Disposition, Error, FrameId, FrameSpec, FrameValue, Status,
        Step, Update,
    },
    journal::Finality,
    snapshot::Cursor,
};
use terminal_domain::{
    multiscale::{Source, TimedBar, Timeframe},
    Bar,
};

const REV: u64 = 27;

fn tf(id: &str) -> Timeframe {
    let source = match id {
        "m5" | "m15" => "m1",
        "mo1" => "mo1",
        _ => panic!("missing fixture timeframe"),
    };
    *Source::parse(source)
        .unwrap()
        .targets()
        .iter()
        .find(|frame| frame.id() == id)
        .unwrap()
}

fn barrier(month_periods: &[i32]) -> Barrier {
    Barrier::new(
        REV,
        vec![
            FrameSpec {
                name: "fast".into(),
                timeframe: tf("m5"),
                ema_periods: vec![1, 2, 4],
            },
            FrameSpec {
                name: "mid".into(),
                timeframe: tf("m15"),
                ema_periods: vec![1, 2],
            },
            FrameSpec {
                name: "context".into(),
                timeframe: tf("mo1"),
                ema_periods: month_periods.into(),
            },
        ],
    )
    .unwrap()
}

fn bar(date: &str, minute: i32, close: i64) -> TimedBar {
    TimedBar {
        minute,
        bar: Bar {
            date: date.into(),
            open: close,
            close,
            high: close + 2,
            low: close - 2,
            volume: 5,
        },
    }
}

fn step(as_of: i64, seq: u64) -> Step {
    Step {
        as_of,
        cursor: Cursor {
            seq,
            config_revision: REV,
        },
    }
}

fn candle<'a>(
    id: &str,
    bar: &'a TimedBar,
    event_at: i64,
    available_at: i64,
    source_seq: u64,
) -> Candle<'a> {
    Candle {
        timeframe: tf(id),
        bar,
        finality: Finality::Final,
        event_at,
        available_at,
        source_seq,
    }
}

fn confirmed<'a>(frame: FrameId, bars: &'a [Candle<'a>]) -> Update<'a> {
    Update {
        frame,
        disposition: Disposition::Confirmed(bars),
    }
}

fn value<'a>(status: Status<'a>) -> FrameValue<'a> {
    match status {
        Status::NotYetReady => panic!("expected at least one bar"),
        Status::Ready(sample) | Status::Warmup { latest: sample, .. } => sample,
    }
}

#[test]
fn simultaneous_5m_15m_closures_commit_together_without_waiting_for_month() {
    let mut barrier = barrier(&[1, 2]);
    let fast = barrier.frame_id("fast").unwrap();
    let mid = barrier.frame_id("mid").unwrap();
    let month = barrier.frame_id("context").unwrap();
    assert!(barrier.latest().is_none());
    let fast_a = bar("2026-03-17", 0, 100);
    let fast_b = bar("2026-03-17", 5, 110);
    let fast_c = bar("2026-03-17", 10, 112);
    let mid_a = bar("2026-03-17", 0, 113);
    let initial = [
        candle("m5", &fast_a, 5, 5, 1),
        candle("m5", &fast_b, 10, 10, 2),
    ];
    let p = barrier
        .commit(step(10, 2), &[fast], &[confirmed(fast, &initial)])
        .unwrap();
    assert!(matches!(
        p.frame(fast).unwrap().status,
        Status::Warmup { remaining: 2, .. }
    ));
    assert_eq!(p.frame(mid).unwrap().status, Status::NotYetReady);
    assert_eq!(p.frame(month).unwrap().status, Status::NotYetReady);

    let fast_close = [candle("m5", &fast_c, 15, 16, 3)];
    let mid_close = [candle("m15", &mid_a, 15, 16, 3)];
    let simultaneous = [confirmed(fast, &fast_close), confirmed(mid, &mid_close)];
    assert_eq!(
        barrier
            .commit(step(16, 3), &[fast, mid], &simultaneous[..1])
            .unwrap_err(),
        Error::DueMismatch {
            index: 1,
            expected: Some(mid),
            actual: None
        }
    );
    assert_eq!(barrier.latest().unwrap().step(), step(10, 2));
    let p = barrier
        .commit(step(16, 3), &[fast, mid], &simultaneous)
        .unwrap();
    assert_eq!(p.step(), step(16, 3));
    assert_eq!(
        p.frames().map(|f| f.name).collect::<Vec<_>>(),
        ["fast", "mid", "context"]
    );
    assert_eq!(value(p.frame(fast).unwrap().status).as_of, 15);
    let mid = value(p.frame(mid).unwrap().status);
    assert_eq!(
        (mid.as_of, mid.available_at, mid.age, mid.source_seq),
        (15, 16, 1, 3)
    );
    assert_eq!(p.frame(month).unwrap().status, Status::NotYetReady);
}

#[test]
fn carries_unaffected_ready_context_and_only_admits_late_closes_when_known() {
    let mut barrier = barrier(&[1, 2]);
    let fast = barrier.frame_id("fast").unwrap();
    let month = barrier.frame_id("context").unwrap();
    let m1 = bar("2026-01-01", 0, 80);
    let m2 = bar("2026-02-01", 0, 90);
    let m3 = bar("2026-03-01", 0, 120);
    let fast_a = bar("2026-04-01", 5, 100);
    let history = [candle("mo1", &m1, 2, 2, 1), candle("mo1", &m2, 4, 6, 2)];
    let p = barrier
        .commit(step(10, 2), &[month], &[confirmed(month, &history)])
        .unwrap();
    let Status::Ready(context) = p.frame(month).unwrap().status else {
        panic!("month warm")
    };
    assert_eq!(
        (
            context.as_of,
            context.available_at,
            context.age,
            context.ema[1].value
        ),
        (4, 6, 6, Some(85.0))
    );
    let p = barrier
        .commit(
            step(15, 3),
            &[fast, month],
            &[
                confirmed(fast, &[candle("m5", &fast_a, 10, 15, 3)]),
                Update {
                    frame: month,
                    disposition: Disposition::AwaitingClose,
                },
            ],
        )
        .unwrap();
    let old = p.frame(month).unwrap();
    assert!(old.awaiting_close);
    let old = value(old.status);
    assert_eq!((old.age, old.bar_count, old.source_seq), (11, 2, 2));
    // The month ended before the last 5m publication but was not yet known at it.
    let p = barrier
        .commit(
            step(20, 3),
            &[month],
            &[confirmed(month, &[candle("mo1", &m3, 9, 18, 3)])],
        )
        .unwrap();
    let now = p.frame(month).unwrap();
    assert!(!now.awaiting_close);
    let now = value(now.status);
    assert_eq!(
        (now.as_of, now.available_at, now.age, now.bar_count),
        (9, 18, 11, 3)
    );
    let fast = value(p.frame(fast).unwrap().status);
    assert_eq!((fast.as_of, fast.bar_count), (10, 1));
}

#[test]
fn every_bar_matches_full_reference_replay_even_when_prices_repeat() {
    let mut barrier = barrier(&[1]);
    let fast = barrier.frame_id("fast").unwrap();
    let mid = barrier.frame_id("mid").unwrap();
    let periods = [1, 2, 4];
    let prices = [100, 100, 125, 125, 125, 108, 108, 105, 130, 130, 110, 110];
    let raw: Vec<_> = (0..60)
        .map(|minute| bar("2026-03-17", minute, prices[minute as usize / 5]))
        .collect();
    let full = analyze_v2("m1", &raw, &periods).unwrap();
    let five = &full[0].points;
    let fifteen = &full[1].points;
    for (i, point) in five.iter().enumerate() {
        let t = (i as i64 + 1) * 5;
        let seq = i as u64 + 1;
        let is_mid_close = (i + 1) % 3 == 0;
        let fast_closes = [candle("m5", &point.bar, t, t, seq)];
        let mid_closes = [candle("m15", &fifteen[i / 3].bar, t, t, seq)];
        let input = [confirmed(fast, &fast_closes), confirmed(mid, &mid_closes)];
        let due = [fast, mid];
        let n = if is_mid_close { 2 } else { 1 };
        let p = barrier
            .commit(step(t, seq), &due[..n], &input[..n])
            .unwrap();
        let fast = value(p.frame(fast).unwrap().status);
        assert_eq!((fast.bar_count, fast.as_of), (seq, t));
        assert_eq!(
            fast.ema.iter().map(|e| e.value).collect::<Vec<_>>(),
            point.ema
        );
        assert_eq!(fast.change_pct, point.change_pct);
        if i == 1 {
            assert_eq!(fast.ema[1].value, Some(100.0)); // Equal price still completes warmup.
            assert_eq!(fast.change_pct, Some(0.0));
        }
        let mid = p.frame(mid).unwrap().status;
        if seq < 3 {
            assert_eq!(mid, Status::NotYetReady);
        } else {
            let current = value(mid);
            assert_eq!(current.bar_count, seq / 3);
            assert_eq!(current.age, seq % 3 * 5);
            let reference = &fifteen[(seq / 3 - 1) as usize];
            assert_eq!(
                current.ema.iter().map(|e| e.value).collect::<Vec<_>>(),
                reference.ema[..2]
            );
            assert_eq!(current.change_pct, reference.change_pct);
        }
    }
}

#[test]
fn rejects_whole_update_if_a_later_frame_is_wrong_even_at_shared_alignment() {
    let mut barrier = barrier(&[1]);
    let fast = barrier.frame_id("fast").unwrap();
    let mid = barrier.frame_id("mid").unwrap();
    let original = bar("2026-04-01", 0, 100);
    let next = bar("2026-04-01", 5, 102);
    barrier
        .commit(
            step(6, 1),
            &[fast],
            &[confirmed(fast, &[candle("m5", &original, 5, 5, 1)])],
        )
        .unwrap();
    let fast_input = [candle("m5", &next, 10, 10, 2)];
    let incorrect = [candle("m5", &original, 15, 15, 3)]; // Aligns to 15m but is not a 15m bar.
    let updates = [confirmed(fast, &fast_input), confirmed(mid, &incorrect)];
    assert!(
        matches!(barrier.commit(step(16, 3), &[fast, mid], &updates), Err(Error::InvalidCandle {
        frame, index: 0, cause: CandleError::WrongTimeframe,
    }) if frame == mid)
    );
    let p = barrier.latest().unwrap();
    assert_eq!(p.step(), step(6, 1));
    assert_eq!(value(p.frame(fast).unwrap().status).bar_count, 1);
    assert_eq!(p.frame(mid).unwrap().status, Status::NotYetReady);
    let correct = [candle("m15", &original, 15, 15, 3)];
    let p = barrier
        .commit(
            step(16, 3),
            &[fast, mid],
            &[confirmed(fast, &fast_input), confirmed(mid, &correct)],
        )
        .unwrap();
    assert_eq!(
        value(p.frame(fast).unwrap().status).ema[1].value,
        Some(101.0)
    );
}

#[test]
fn rejects_future_retroactive_unconfirmed_and_out_of_sequence_inputs() {
    let mut barrier = barrier(&[1]);
    let fast = barrier.frame_id("fast").unwrap();
    let first = bar("2026-03-17", 5, 100);
    let next = bar("2026-03-17", 10, 102);
    let invalid = bar("2026-03-17", 11, 102);
    barrier
        .commit(
            step(10, 2),
            &[fast],
            &[confirmed(fast, &[candle("m5", &first, 10, 10, 2)])],
        )
        .unwrap();
    let good = candle("m5", &next, 15, 15, 3);
    let cases = [
        (
            Candle {
                available_at: 21,
                ..good
            },
            CandleError::InvalidAvailability,
        ),
        (
            Candle {
                event_at: 16,
                ..good
            },
            CandleError::InvalidAvailability,
        ),
        (
            Candle {
                event_at: 9,
                available_at: 10,
                ..good
            },
            CandleError::BeforePublishedCut,
        ),
        (
            Candle {
                finality: Finality::Forming,
                ..good
            },
            CandleError::NotConfirmed,
        ),
        (
            Candle {
                source_seq: 4,
                ..good
            },
            CandleError::InvalidCursor,
        ),
        (
            Candle {
                source_seq: 1,
                ..good
            },
            CandleError::InvalidCursor,
        ),
        (
            Candle {
                bar: &first,
                ..good
            },
            CandleError::NonAscendingBar,
        ),
        (
            Candle {
                bar: &invalid,
                ..good
            },
            CandleError::MisalignedBar,
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            barrier
                .commit(step(20, 3), &[fast], &[confirmed(fast, &[input])])
                .unwrap_err(),
            Error::InvalidCandle {
                frame: fast,
                index: 0,
                cause: expected
            }
        );
        assert_eq!(barrier.latest().unwrap().step(), step(10, 2));
    }
    let p = barrier
        .commit(step(20, 3), &[fast], &[confirmed(fast, &[good])])
        .unwrap();
    assert_eq!(value(p.frame(fast).unwrap().status).bar_count, 2);
}

#[test]
fn config_and_step_fences_reject_old_generation_handles_and_partial_republication() {
    let mut barrier = barrier(&[1]);
    let fast = barrier.frame_id("fast").unwrap();
    let other = Barrier::new(
        REV + 1,
        vec![FrameSpec {
            name: "fast".into(),
            timeframe: tf("m5"),
            ema_periods: vec![1],
        }],
    )
    .unwrap();
    let foreign = other.frame_id("fast").unwrap();
    let cold = barrier.commit(step(4, 0), &[], &[]).unwrap();
    assert_eq!(cold.frame(fast).unwrap().status, Status::NotYetReady);
    assert!(cold.frame(foreign).is_none());
    let wrong = Step {
        cursor: Cursor {
            seq: 1,
            config_revision: REV + 1,
        },
        as_of: 5,
    };
    assert!(matches!(
        barrier.commit(wrong, &[], &[]),
        Err(Error::Generation { .. })
    ));
    assert!(matches!(
        barrier.commit(
            step(6, 2),
            &[foreign],
            &[Update {
                frame: foreign,
                disposition: Disposition::AwaitingClose,
            }]
        ),
        Err(Error::Generation { .. })
    ));
    let duplicate = Update {
        frame: fast,
        disposition: Disposition::AwaitingClose,
    };
    assert_eq!(
        barrier
            .commit(step(6, 2), &[fast, fast], &[duplicate, duplicate])
            .unwrap_err(),
        Error::UpdateOrder(fast)
    );
    assert!(
        !barrier
            .latest()
            .unwrap()
            .frame(fast)
            .unwrap()
            .awaiting_close
    );
    barrier.commit(step(6, 2), &[], &[]).unwrap();
    assert_eq!(
        barrier.commit(step(6, 3), &[], &[]).unwrap_err(),
        Error::StepNotAscending
    );
    assert_eq!(
        barrier.commit(step(7, 1), &[], &[]).unwrap_err(),
        Error::CursorRegressed
    );
    assert_eq!(barrier.latest().unwrap().step(), step(6, 2));
}

#[test]
fn window_timeout_retains_ready_but_unaligned_context_until_late_delivery() {
    use terminal_domain::multiscale::Interval;

    let mut barrier = barrier(&[1]);
    let fast = barrier.frame_id("fast").unwrap();
    let mid = barrier.frame_id("mid").unwrap();
    let month = barrier.frame_id("context").unwrap();
    let old_a = bar("2026-03-17", 0, 100);
    let old_b = bar("2026-03-17", 15, 110);
    let next_mid = bar("2026-03-17", 30, 120);
    let next_fast = bar("2026-03-17", 0, 115);
    let history = [
        candle("m15", &old_a, 5, 5, 1),
        candle("m15", &old_b, 10, 10, 2),
    ];
    let p = barrier
        .commit(step(10, 2), &[mid], &[confirmed(mid, &history)])
        .unwrap();
    assert!(p.aligned(mid, Interval::Minutes(15), 0).unwrap().is_some());
    assert!(p.aligned(mid, Interval::Minutes(5), 10).is_err());

    let due = [fast, mid];
    let fast_close = [candle("m5", &next_fast, 15, 16, 3)];
    let updates = [
        confirmed(fast, &fast_close),
        Update {
            frame: mid,
            disposition: Disposition::AwaitingClose,
        },
    ];
    let mut window = barrier.close_window(15, 3, &due).unwrap();
    assert_eq!(window.deadline(), 18);
    assert!(window.try_commit(step(16, 3), &updates).unwrap().is_none());
    let p = window.try_commit(step(18, 3), &updates).unwrap().unwrap();
    assert_eq!(p.step(), step(18, 3));
    let previous = p.frame(mid).unwrap();
    assert!(previous.awaiting_close);
    assert!(matches!(previous.status, Status::Ready(_)));
    assert_eq!(
        (value(previous.status).age, value(previous.status).bar_count),
        (8, 2)
    );
    assert!(p
        .aligned(mid, Interval::Minutes(15), 100)
        .unwrap()
        .is_none());
    assert_eq!(p.frame(month).unwrap().status, Status::NotYetReady);
    assert!(window.try_commit(step(19, 3), &updates).is_err());

    let late = [candle("m15", &next_mid, 15, 19, 4)];
    let p = barrier
        .commit(step(19, 4), &[mid], &[confirmed(mid, &late)])
        .unwrap();
    assert!(!p.frame(mid).unwrap().awaiting_close);
    assert_eq!(
        p.aligned(mid, Interval::Minutes(15), 4)
            .unwrap()
            .unwrap()
            .age,
        4
    );
    assert!(p.aligned(mid, Interval::Minutes(15), 3).unwrap().is_none());
}

#[test]
fn window_rejects_bad_attempts_and_releases_all_confirmed_early() {
    use terminal_domain::multiscale::Interval;

    let mut barrier = barrier(&[1]);
    let fast = barrier.frame_id("fast").unwrap();
    let mid = barrier.frame_id("mid").unwrap();
    let month = barrier.frame_id("context").unwrap();
    let foreign_barrier = Barrier::new(
        REV + 1,
        vec![FrameSpec {
            name: "fast".into(),
            timeframe: tf("m5"),
            ema_periods: vec![1],
        }],
    )
    .unwrap();
    let foreign = foreign_barrier.frame_id("fast").unwrap();
    assert!(barrier.close_window(15, 3, &[]).is_err());
    assert!(barrier.close_window(i64::MAX, 1, &[fast]).is_err());

    let due = [fast, mid];
    let fast_bar = bar("2026-03-17", 0, 100);
    let mid_bar = bar("2026-03-17", 0, 101);
    let fast_close = [candle("m5", &fast_bar, 15, 16, 2)];
    let mid_close = [candle("m15", &mid_bar, 15, 17, 3)];
    let awaiting = Update {
        frame: mid,
        disposition: Disposition::AwaitingClose,
    };
    let pending = [confirmed(fast, &fast_close), awaiting];
    let mut window = barrier.close_window(15, 3, &due).unwrap();
    assert!(window.try_commit(step(14, 2), &pending).is_err());
    assert!(window.try_commit(step(16, 2), &pending[..1]).is_err());
    let wrong = [candle("m15", &mid_bar, 14, 16, 2)];
    assert!(window
        .try_commit(step(16, 2), &[pending[0], confirmed(mid, &wrong)])
        .is_err());
    let forming = [Candle {
        finality: Finality::Forming,
        ..mid_close[0]
    }];
    assert!(window
        .try_commit(step(17, 3), &[pending[0], confirmed(mid, &forming)])
        .is_err());
    let late = [candle("m15", &mid_bar, 15, 19, 3)];
    assert!(window
        .try_commit(step(20, 3), &[pending[0], confirmed(mid, &late)])
        .is_err());
    assert!(window.try_commit(step(16, 2), &pending).unwrap().is_none());
    assert!(window.try_commit(step(15, 2), &pending).is_err());
    assert!(window.try_commit(step(17, 1), &pending).is_err());
    let p = window
        .try_commit(step(17, 3), &[pending[0], confirmed(mid, &mid_close)])
        .unwrap()
        .unwrap();
    assert_eq!(p.step(), step(17, 3));
    assert_eq!(p.frame(month).unwrap().status, Status::NotYetReady);
    assert!(p
        .aligned(fast, Interval::Minutes(5), 100)
        .unwrap()
        .is_none()); // Still warming up.
    assert!(p.aligned(foreign, Interval::Minutes(5), 100).is_err());
}
