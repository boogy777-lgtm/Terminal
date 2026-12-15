use terminal_analytics::events::{
    known_in, CalendarEvent, CalendarKind, DerivativeEvent, DerivativeKind, NewsRelease, Record,
};
use terminal_analytics::macro_context::{
    correlation, lagged_pairs, Association, Change, Interval, Join, Series, SeriesKey,
};
use terminal_analytics::shock::{Detector, Direction, Origin, Phase, ShockInput};
use terminal_analytics::{
    review, review_as_of, review_with, Breakout, Finalized, Settings, ZoneReaction,
};
use terminal_application::aggregate;
use terminal_domain::{multiscale::TimedBar, Bar};

fn row(i: usize, open: i64, high: i64, low: i64, close: i64) -> TimedBar {
    TimedBar {
        bar: Bar {
            date: "2026-09-10".into(),
            open,
            high,
            low,
            close,
            volume: 0,
        },
        minute: i as i32,
    }
}

fn ramp(n: usize, step: i64, origin: i64) -> Vec<TimedBar> {
    (0..n)
        .map(|i| {
            let close = origin + i as i64 * step;
            row(i, close, close + 2, close - 2, close)
        })
        .collect()
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
}

#[test]
fn numerical_v1_seed_scale_and_warmup_golden() {
    let up = ramp(7, 1, 100);
    let settings = Settings {
        indicator_period: 3,
        ema_periods: &[3, 5],
        ..Settings::default()
    };
    let a = review_with(&up[..2], settings).unwrap();
    assert_eq!(
        (a.atr, a.rsi, a.adx, a.ema[0].value),
        (None, None, None, None)
    );
    let a = review_with(&up[..3], settings).unwrap();
    assert_eq!(
        (a.atr, a.rsi, a.ema[0].value, a.ema[0].relative_slope),
        (Some(4.0), None, Some(101.0), None)
    );
    let a = review_with(&up[..4], settings).unwrap();
    assert_eq!(
        (a.rsi, a.ema[0].value, a.ema_spread),
        (Some(100.0), Some(102.0), None)
    );
    let a = review_with(&up[..5], settings).unwrap();
    assert_eq!(
        (a.adx, a.ema_spread, a.ema_spread_change),
        (None, Some(1.0), None)
    );
    let a = review_with(&up[..6], settings).unwrap();
    let adx = a.adx.unwrap();
    let seeded_fraction = 1.0 - (2.0_f64 / 3.0).powi(5);
    near(adx.value, seeded_fraction);
    near(adx.plus_di, seeded_fraction / 4.0);
    near(adx.minus_di, 0.0);
    let large = ramp(6, 1, i64::MAX - 16);
    near(
        review_with(&large, settings).unwrap().adx.unwrap().plus_di,
        adx.plus_di,
    );
    let down = review_with(&ramp(10, -1, 100), settings).unwrap();
    assert_eq!(down.rsi, Some(0.0));
    assert_eq!(down.adx.unwrap().plus_di, 0.0);
    let flat: Vec<_> = (0..8).map(|i| row(i, 100, 100, 100, 100)).collect();
    let a = review_with(&flat, settings).unwrap();
    assert_eq!(
        (a.atr, a.rsi, a.adx.unwrap().value),
        (Some(0.0), Some(50.0), 0.0)
    );
    assert_eq!(a.candle.unwrap().close_location, None);
}

#[test]
fn accepts_long_yata_period_and_rejects_non_normalized_data() {
    let bars = ramp(600, 1, 100);
    let settings = Settings {
        indicator_period: 300,
        ema_periods: &[300],
        ..Settings::default()
    };
    assert!(review_with(&bars[..599], settings).unwrap().adx.is_none());
    let a = review_with(&bars, settings).unwrap();
    assert_eq!(
        (a.atr, a.rsi, a.ema[0].value),
        (Some(4.0), Some(100.0), Some(549.5))
    );
    near(a.adx.unwrap().value, 1.0 - (299.0_f64 / 300.0).powi(599));
    assert!(review(&[row(0, 0, 1, 0, 1)])
        .unwrap_err()
        .to_string()
        .contains("positive"));
    assert!(review(&[bars[1].clone(), bars[0].clone()]).is_err());
    assert!(review_with(
        &bars,
        Settings {
            indicator_period: 4097,
            ..settings
        }
    )
    .is_err());
    assert_eq!(Change::Absolute.scaled(-5, 0).unwrap(), 5.0);
    assert!(Change::Log.scaled(0, 100).is_err());
    assert!(Change::Log.scaled(-1, 2).is_err());
    assert!(Change::Absolute.apply(f64::NAN, 1.0).is_err());
    assert!(Change::Fraction.apply(1.0, f64::INFINITY).is_err());
}

#[test]
fn actual_range_gap_and_rsi_seed_are_not_close_only() {
    let bars = [
        row(0, 100, 101, 99, 100),
        row(1, 109, 110, 108, 109),
        row(2, 109, 109, 104, 106),
        row(3, 106, 107, 104, 106),
    ];
    let settings = Settings {
        indicator_period: 3,
        ..Settings::default()
    };
    assert_eq!(
        review_with(&bars[..3], settings).unwrap().atr,
        Some(17.0 / 3.0)
    );
    let final_context = review_with(&bars, settings).unwrap();
    near(final_context.rsi.unwrap(), 75.0);
    near(final_context.atr.unwrap(), (17.0 / 3.0 * 2.0 + 3.0) / 3.0);
}

#[test]
fn structure_respects_finalization_and_separates_wicks_from_closes() {
    // One session: open, extremes, first m1 close, final m5 close.
    let m1: Vec<_> = [
        (100, 104, 98, 102, 102),
        (102, 111, 101, 107, 107),
        (107, 108, 100, 102, 102),
        (102, 113, 102, 112, 108), // Breaks 111 on m1, but not on m5.
        (108, 115, 104, 114, 114),
    ]
    .into_iter()
    .enumerate()
    .flat_map(|(bucket, (open, high, low, first_close, close))| {
        (0..5).map(move |offset| {
            let minute = bucket * 5 + offset;
            match offset {
                0 => row(minute, open, high, low, first_close),
                1 => row(
                    minute,
                    first_close,
                    first_close.max(close),
                    first_close.min(close),
                    close,
                ),
                _ => row(minute, close, close, close, close),
            }
        })
    })
    .collect();
    let bars = aggregate("m5", 0, &m1).unwrap();
    assert_eq!(
        bars.iter().map(|b| b.minute).collect::<Vec<_>>(),
        [0, 5, 10, 15, 20]
    );
    // Actual finalization is deliberately later than each nominal close.
    let available_at = [7, 12, 18, 23, 28];
    let observations: Vec<_> = bars
        .iter()
        .zip(available_at)
        .map(|(bar, available_at)| Finalized { bar, available_at })
        .collect();
    let settings = Settings {
        pivot_radius: 1,
        ..Settings::default()
    };
    let replay = |as_of| review_as_of(&observations, as_of, settings).unwrap();
    let cuts = [
        (5, 0),
        (6, 0),
        (7, 1),
        (10, 1),
        (12, 2),
        (15, 2),
        (17, 2),
        (18, 3),
        (19, 3),
        (20, 3),
        (22, 3),
        (23, 4),
        (25, 4),
        (27, 4),
        (28, 5),
    ];
    for (as_of, known) in cuts {
        let then = review_as_of(&observations[..known], as_of, settings).unwrap();
        assert_eq!(then.bar_count, known, "as_of={as_of}");
        assert_eq!(
            replay(as_of),
            then,
            "as_of={as_of}: future bars changed the cut"
        );
    }

    assert!(replay(17).structure.high.is_none());
    let confirmed = replay(18);
    let peak = confirmed.structure.high.unwrap();
    assert_eq!(
        (peak.index, peak.confirmed_at_index, peak.price),
        (1, 2, 111)
    );
    assert!(m1[15].bar.close > peak.price);
    assert_eq!(replay(19), confirmed); // Inside m5 after the m1 breach.
    assert!(confirmed.structure.low.is_none());

    let sweep = replay(23).structure;
    assert_eq!(sweep.high, Some(peak));
    let trough = sweep.low.unwrap();
    assert_eq!(
        (trough.index, trough.confirmed_at_index, trough.price),
        (2, 3, 100)
    );
    assert_eq!(sweep.closed_breakout, None);
    assert_eq!(sweep.wick_sweeps, vec![Breakout::UpperSweep]);
    assert_eq!(sweep.zones[0].last_reaction, Some(ZoneReaction::Bounce));
    assert!(sweep.zones[0].currently_resistance && !sweep.zones[0].flipped);
    near(sweep.fibonacci[2].price, 105.5);
    assert_eq!(sweep.impulse.unwrap().1.price, 100);
    let close = replay(28).structure;
    assert_eq!(
        close.closed_breakout,
        Some(Breakout::Up {
            change_of_character: false
        })
    );
    assert!(!close.zones[0].currently_resistance);
    assert!(close.zones[0].flipped);
}

#[test]
fn live_shock_needs_no_candle_close_and_ack_is_not_recovery() {
    let mut detector = Detector::new(0.5, 2.0, 4.0, 5).unwrap();
    let input = |available_at, last, origin| ShockInput {
        available_at,
        origin,
        last,
        confirmed_reference: 100,
        prior_scale: Some(5.0),
    };
    let drop = detector.observe(input(11, 76, Origin::Comparable)).unwrap();
    assert_eq!(
        (drop.phase, drop.direction),
        (Phase::Shock, Some(Direction::Down))
    );
    assert_eq!(detector.acknowledge().phase, Phase::Shock);
    assert!(
        detector
            .observe(input(12, 72, Origin::Comparable))
            .unwrap()
            .acknowledged
    );
    assert_eq!(
        detector
            .observe(input(13, 99, Origin::Comparable))
            .unwrap()
            .phase,
        Phase::Recovery
    );
    assert_eq!(
        detector
            .observe(input(17, 100, Origin::Comparable))
            .unwrap()
            .phase,
        Phase::Recovery
    );
    let normal = detector
        .observe(input(18, 100, Origin::Comparable))
        .unwrap();
    assert_eq!(
        (normal.phase, normal.acknowledged, normal.direction),
        (Phase::Normal, false, None)
    );
}

#[test]
fn only_comparable_gap_can_start_shock_at_the_same_magnitude() {
    let gap = ShockInput {
        available_at: 20,
        origin: Origin::Comparable,
        last: 70,
        confirmed_reference: 100,
        prior_scale: Some(5.0),
    };
    let observe = |input| {
        Detector::new(0.5, 2.0, 4.0, 5)
            .unwrap()
            .observe(input)
            .unwrap()
    };
    for origin in [
        Origin::Rollover,
        Origin::CorporateAction,
        Origin::Correction,
        Origin::Unknown,
    ] {
        let state = observe(ShockInput { origin, ..gap });
        assert_eq!(
            (state.phase, state.direction, state.normalized_move),
            (Phase::Normal, None, None),
            "origin={origin:?}"
        );
    }
    let comparable = observe(gap);
    assert_eq!(
        (
            comparable.phase,
            comparable.direction,
            comparable.normalized_move
        ),
        (Phase::Shock, Some(Direction::Down), Some(-6.0))
    );
}

#[test]
fn scheduled_windows_product_rolls_and_published_news_replay_by_availability() {
    let contract = |id: &str, product: &str, event_at, available_at, kind| Record {
        id: id.into(),
        revision: 1,
        event_at,
        available_at,
        expires_at: None,
        payload: DerivativeEvent {
            venue: "venue".into(),
            product: product.into(),
            contract: "SEP26".into(),
            kind,
        },
    };
    let a = contract("provider/a", "A", 30, 11, DerivativeKind::Expiration);
    let b = contract("provider/b", "B", 25, 16, DerivativeKind::Expiration);
    let roll = contract(
        "provider/roll",
        "B",
        20,
        12,
        DerivativeKind::Rollover {
            next_contract: "DEC26".into(),
        },
    );
    let moved_b = Record {
        revision: 2,
        event_at: 32,
        available_at: 27,
        ..b.clone()
    };
    let derivatives = [moved_b.clone(), b.clone(), roll.clone(), a.clone()];
    for (as_of, expected) in [
        (10, vec![]),
        (11, vec![&a]),
        (12, vec![&roll, &a]),
        (15, vec![&roll, &a]),
        (16, vec![&roll, &b, &a]),
        (26, vec![&roll, &b, &a]),
        (27, vec![&roll, &a]),
    ] {
        assert_eq!(
            known_in(&derivatives, 19, 30, as_of).unwrap(),
            expected,
            "as_of={as_of}"
        );
    }
    // At t=27 the revision moves B out of the old window; do not resurrect revision 1.
    assert_eq!(known_in(&derivatives, 31, 32, 27).unwrap(), [&moved_b]);
    let calendar = [Record {
        id: "venue/q4".into(),
        revision: 1,
        event_at: 40,
        available_at: 14,
        expires_at: None,
        payload: CalendarEvent {
            calendar: "venue/trading".into(),
            kind: CalendarKind::QuarterEnd,
        },
    }];
    assert!(known_in(&calendar, 40, 42, 13).unwrap().is_empty());
    assert_eq!(known_in(&calendar, 40, 42, 14).unwrap(), [&calendar[0]]);
    assert!(known_in(&calendar, 41, 42, 14).unwrap().is_empty());
    let scheduled = Record {
        id: "source/release".into(),
        revision: 1,
        event_at: 22,
        available_at: 15,
        expires_at: None,
        payload: NewsRelease {
            source: "source".into(),
            assets: vec!["A".into()],
            unit: "bps".into(),
            actual: None,
            consensus: Some(0.0),
        },
    };
    let published = Record {
        revision: 2,
        available_at: 24,
        expires_at: Some(31),
        payload: NewsRelease {
            actual: Some(-5.0),
            ..scheduled.payload.clone()
        },
        ..scheduled.clone()
    };
    let revisions = [published.clone(), scheduled.clone(), published.clone()];
    for (as_of, expected, surprise) in [
        (14, vec![], None),
        (15, vec![&scheduled], None),
        (22, vec![&scheduled], None), // Nominal release, value still unknown.
        (23, vec![&scheduled], None),
        (24, vec![&published], Some(-5.0)),
        (30, vec![&published], Some(-5.0)),
        (31, vec![], None), // Expired revision must not reveal the old schedule again.
    ] {
        let visible = known_in(&revisions, 20, 23, as_of).unwrap();
        assert_eq!(visible, expected, "as_of={as_of}");
        assert_eq!(
            visible
                .first()
                .and_then(|event| event.surprise(as_of).unwrap()),
            surprise,
            "as_of={as_of}"
        );
    }
    assert_eq!(published.surprise(23).unwrap(), None);
    assert_eq!(published.surprise(31).unwrap(), None);
}

fn key(name: &str) -> SeriesKey {
    SeriesKey {
        instrument: name.into(),
        series: format!("{name}/m1"),
        lineage: "provider/v1".into(),
    }
}

#[test]
fn macro_uses_exact_intervals_prior_availability_and_explicit_factor_lineage() {
    let intervals = |values: &[i64]| {
        values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let start = i as i64;
                Interval {
                    start,
                    end: start + 1,
                    available_at: start + 1,
                    from: 100,
                    to: 100 + v,
                }
            })
            .collect::<Vec<_>>()
    };
    let target_key = key("instrument");
    let factor_key = key("DXY");
    let proxy_key = key("proxy/USD");
    let target_rows = intervals(&[0, 1, 2, 5, 3]);
    let mut factor_rows = intervals(&[1, 2, 5, 3]);
    factor_rows[1].available_at = 3; // Too late to forecast the third target interval.
    let target = Series {
        key: &target_key,
        intervals: &target_rows,
        change: Change::Absolute,
    };
    let factor = Series {
        key: &factor_key,
        intervals: &factor_rows,
        change: Change::Absolute,
    };
    let join = Join {
        expected_factor: &factor_key,
        lag: 1,
        max_age: 0,
        as_of: 5,
    };
    let pairs = lagged_pairs(target, factor, join).unwrap();
    assert_eq!(
        pairs.iter().map(|p| p.target_start).collect::<Vec<_>>(),
        [1, 3, 4]
    );
    let Association::Measured {
        pairs,
        correlation: Some(c),
    } = correlation(target, Some(factor), join).unwrap()
    else {
        panic!("no measured correlation")
    };
    assert_eq!(pairs, 3);
    near(c, 1.0);
    assert_eq!(
        correlation(target, None, join).unwrap(),
        Association::Unavailable
    );
    assert_eq!(
        correlation(
            target,
            Some(Series {
                key: &proxy_key,
                ..factor
            }),
            join
        )
        .unwrap(),
        Association::OutOfDomain
    );
}
