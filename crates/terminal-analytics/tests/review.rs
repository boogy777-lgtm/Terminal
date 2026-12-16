//! ASSISTANT round 6: causal historical observations (workspace Rust toolchain).
//! Reproduce on Windows/Linux with `cargo test --locked -p terminal-analytics --test review`.

use terminal_analytics::ferro::analyze_reviewed_v1;
use terminal_application::{
    analyze_v2, Bias, Observation, ObservationKind as Kind, RangePosition, ReviewedSeries,
};
use terminal_domain::multiscale::TimedBar;
use terminal_domain::Bar;

fn timestamp(day: usize) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        2020 + day / (28 * 12),
        day / 28 % 12 + 1,
        day % 28 + 1
    )
}

fn bar(day: usize, minute: i32, [close, high, low, volume]: [i64; 4]) -> TimedBar {
    TimedBar {
        bar: Bar {
            date: timestamp(day),
            open: close,
            high,
            low,
            close,
            volume,
        },
        minute,
    }
}

fn daily(prices: impl IntoIterator<Item = [i64; 4]>) -> Vec<TimedBar> {
    prices
        .into_iter()
        .enumerate()
        .map(|(i, prices)| bar(i, 0, prices))
        .collect()
}

fn review_daily(bars: &[TimedBar]) -> ReviewedSeries {
    analyze_reviewed_v1("d1", bars, &[7, 50, 21])
        .unwrap()
        .pop()
        .unwrap()
}

#[test]
fn brief_depends_on_both_requested_emas_and_warms_up_per_timeframe() {
    let bars: Vec<_> = (0..197)
        .map(|i| bar(i / 24, (i % 24) as i32 * 60, [100, 110, 90, 10]))
        .collect();
    for (count, ready) in [
        (0, [false, false, false]),
        (49, [false, false, false]),
        (50, [true, false, false]),
        (196, [true, false, false]),
        (197, [true, true, false]),
    ] {
        let reviewed = analyze_reviewed_v1("h1", &bars[..count], &[50, 7, 21]).unwrap();
        assert_eq!(
            reviewed
                .iter()
                .map(|s| s.brief.is_some())
                .collect::<Vec<_>>(),
            ready,
            "readiness for {count} hourly inputs"
        );
        for brief in reviewed.into_iter().filter_map(|s| s.brief) {
            assert_eq!(brief.bias, Bias::Mixed);
            assert_eq!((brief.upper, brief.lower), (110, 90));
            assert_eq!(brief.position, RangePosition::Inside);
            assert!(brief.events.is_empty());
        }
    }
    for periods in [[21, 49], [20, 50], [20, 49]] {
        let reviewed = analyze_reviewed_v1("h1", &bars, &periods).unwrap();
        assert!(reviewed.iter().all(|s| s.brief.is_none()));
    }
}

#[test]
fn strict_range_equals_inside_and_excludes_current_and_future_bars() {
    let bars = daily([[100, 110, 90, 10]; 50].into_iter().chain([
        [110, 120, 90, 15],
        [121, 200, 90, 10],
        [90, 110, 80, 10],
        [79, 110, 1, 10],
    ]));
    for (end, bounds, position) in [
        (51, (110, 90), RangePosition::Inside),
        (52, (120, 90), RangePosition::Above),
        (53, (200, 90), RangePosition::Inside),
        (54, (200, 80), RangePosition::Below),
    ] {
        let brief = review_daily(&bars[..end]).brief.unwrap();
        assert_eq!((brief.upper, brief.lower), bounds, "prefix {end}");
        assert_eq!(brief.position, position, "prefix {end}");
    }
    let reviewed = review_daily(&bars);
    let brief = reviewed.brief.unwrap();
    let ema21 = |index: usize| reviewed.series.points[index].ema[2].unwrap();
    assert_eq!(brief.bias, Bias::Down);
    assert_eq!(
        brief.events,
        [
            observation(53, Kind::BreakLow, 80.0),
            observation(52, Kind::CrossDown, ema21(52)),
            observation(51, Kind::BreakHigh, 120.0),
            observation(50, Kind::CrossUp, ema21(50)),
            observation(50, Kind::Volume, 1.5),
        ]
    );
}

#[test]
fn donchian_preserves_adjacent_extremes_across_the_full_price_range() {
    let mut bars = daily(std::iter::repeat_n([100, 110, 90, 0], 51));
    bars[31].bar.high = i64::MAX - 1;
    bars[32].bar.low = 1;
    bars[50].bar.high = i64::MAX;
    bars[50].bar.close = i64::MAX;
    let brief = review_daily(&bars).brief.unwrap();
    assert_eq!((brief.lower, brief.upper), (1, i64::MAX - 1));
    assert_eq!(brief.position, RangePosition::Above);
}

#[test]
fn range_moves_are_signed_from_latest_close_to_each_boundary() {
    for (close, high, low, upper_pct, lower_pct) in [
        (100, 100, 100, 0.0, 0.0),
        (100, 110, 90, 10.0, -10.0),
        (125, 110, 90, -12.0, -28.0),
        (80, 110, 90, 37.5, 12.5),
    ] {
        let bars = daily(
            [[100, high, low, 0]; 49]
                .into_iter()
                .chain([[close, close, close, 0]]),
        );
        let brief = review_daily(&bars).brief.unwrap();
        assert!(
            (brief.upper_move_pct - upper_pct).abs() < 1e-12
                && (brief.lower_move_pct - lower_pct).abs() < 1e-12,
            "close {close}, bounds {low}..={high}: expected ({upper_pct}, {lower_pct}), got ({}, {})",
            brief.upper_move_pct,
            brief.lower_move_pct
        );
    }

    let near_max = daily(
        [i64::MAX - 1; 49]
            .into_iter()
            .chain([i64::MAX])
            .map(|close| [close, close, close, 0]),
    );
    let brief = review_daily(&near_max).brief.unwrap();
    let one_unit_down_pct = -100.0 / i64::MAX as f64;
    assert_eq!(brief.upper_move_pct, one_unit_down_pct);
    assert_eq!(brief.lower_move_pct, one_unit_down_pct);
}

#[test]
fn crosses_use_each_bars_own_ema_and_require_strict_current_side() {
    let bars = daily(
        [100; 50]
            .into_iter()
            .chain([111, 101, 90, 89, 100, 300])
            .map(|close| [close, 400, 1, 0]),
    );
    let equal = review_daily(&bars[..52]);
    assert_eq!(equal.series.points[51].ema[2], Some(101.0));
    assert_eq!(equal.brief.unwrap().bias, Bias::Mixed);

    let reviewed = review_daily(&bars);
    let points = reviewed.series.points;
    let brief = reviewed.brief.unwrap();
    assert_eq!(brief.bias, Bias::Up);
    // At 55 the close stays above its own EMA21, despite EMA21 moving
    // above the previous close. This is not a second crossover.
    assert!(points[55].ema[2].unwrap() > 100.0);
    assert_eq!(
        brief.events,
        [
            observation(54, Kind::CrossUp, points[54].ema[2].unwrap()),
            observation(52, Kind::CrossDown, 100.0),
            observation(50, Kind::CrossUp, 101.0),
        ]
    );
}

#[test]
fn cross_comparison_preserves_integer_close_precision_above_two_to_the_53() {
    let base = 1_i64 << 53;
    let bars = daily(
        [base; 50]
            .into_iter()
            .chain([base - 1, base + 1])
            .map(|close| [close, base + 10, base - 10, 0]),
    );
    let reviewed = review_daily(&bars);
    assert_eq!(reviewed.series.points[51].ema[2], Some(base as f64));
    assert_eq!(
        reviewed.brief.unwrap().events,
        [
            observation(51, Kind::CrossUp, base as f64),
            observation(50, Kind::CrossDown, base as f64),
        ]
    );
}

#[test]
fn volume_threshold_is_exact_and_uses_only_preceding_nonzero_mean() {
    let huge_mean = i64::MAX / 3 * 2;
    let huge_threshold = i64::MAX / 3 * 3;
    for (prior, previous, current, expected) in [
        (10, 10, 14, None),
        (10, 10, 15, Some(1.5)),
        (10, 10, 16, Some(1.6)),
        (10, 11, 15, None),
        (0, 0, 0, None),
        (0, 0, i64::MAX, None),
        (huge_mean, huge_mean, huge_threshold - 1, None),
        (huge_mean, huge_mean, huge_threshold, Some(1.5)),
        (i64::MAX, i64::MAX, i64::MAX, None),
    ] {
        let bars = daily(
            [prior; 48]
                .into_iter()
                .chain([previous, current])
                .map(|volume| [100, 100, 100, volume]),
        );
        let events = review_daily(&bars).brief.unwrap().events;
        assert_eq!(
            events,
            expected
                .map(|ratio| observation(49, Kind::Volume, ratio))
                .as_slice(),
            "prior={prior}, previous={previous}, current={current}"
        );
    }
}

#[test]
fn review_preserves_truncated_v2_points_and_indexes_last_twenty_target_bars() {
    let bars: Vec<_> = (0..640)
        .map(|i| {
            let close = 1_000 + i as i64;
            bar(i / 24, (i % 24) as i32 * 60, [close, close, close, 0])
        })
        .collect();
    let periods = [50, 1, 21];
    let reviewed = analyze_reviewed_v1("h1", &bars, &periods).unwrap();
    let replayed = analyze_v2("h1", &bars, &periods).unwrap();
    assert_eq!(reviewed[0].series.points[0].bar, bars[40]);
    for ((reviewed, replayed), expected_count) in
        reviewed.into_iter().zip(replayed).zip([600, 160, 54])
    {
        assert_eq!(reviewed.series, replayed);
        let points = reviewed.series.points;
        assert_eq!(points.len(), expected_count);
        let brief = reviewed.brief.unwrap();
        assert_eq!(brief.bias, Bias::Up);
        assert_eq!(brief.position, RangePosition::Above);
        assert_eq!(brief.upper, points[expected_count - 2].bar.bar.high);
        assert_eq!(brief.lower, points[expected_count - 21].bar.bar.low);
        assert_eq!(
            brief.events,
            (expected_count - 20..expected_count)
                .rev()
                .map(|i| observation(i, Kind::BreakHigh, points[i - 1].bar.bar.high as f64))
                .collect::<Vec<_>>()
        );
    }
}

fn observation(index: usize, kind: Kind, reference: f64) -> Observation {
    Observation {
        index,
        kind,
        reference,
    }
}
