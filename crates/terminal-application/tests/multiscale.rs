use terminal_application::{analyze, analyze_v2, fixture, Series};
use terminal_domain::multiscale::{MultiscaleError, TimedBar};
use terminal_domain::Bar;

fn bar(date: &str, minute: i32, [open, high, low, close, volume]: [i64; 5]) -> TimedBar {
    TimedBar {
        bar: Bar {
            date: date.into(),
            open,
            high,
            low,
            close,
            volume,
        },
        minute,
    }
}

fn stamps(series: &Series) -> Vec<i32> {
    series.points.iter().map(|point| point.bar.minute).collect()
}

fn timeframe_ids(series: &[Series]) -> Vec<&str> {
    series.iter().map(|series| series.timeframe).collect()
}

#[test]
fn clock_hours_aggregate_to_midnight_buckets_before_running_indicators() {
    let bars = [
        bar("2024-02-29", 180, [100, 113, 98, 110, 2]),
        bar("2024-02-29", 240, [111, 125, 109, 120, 3]),
        bar("2024-02-29", 420, [124, 130, 107, 116, 5]),
        bar("2024-02-29", 720, [116, 141, 114, 132, 7]),
        bar("2024-03-01", 60, [130, 145, 125, 142, 11]),
    ];
    let series = analyze_v2("h1", &bars, &[1, 2]).unwrap();
    assert_eq!(timeframe_ids(&series), ["h1", "h4", "h12"]);
    assert!(series[0].points.iter().map(|p| &p.bar).eq(&bars));
    assert_eq!(stamps(&series[1]), [0, 240, 720, 0]);
    assert_eq!(
        series[1].points[1].bar,
        bar("2024-02-29", 240, [111, 130, 107, 116, 8])
    );
    assert_eq!(stamps(&series[2]), [0, 720, 0]);
    let points = &series[2].points;
    assert_eq!(points[0].bar, bar("2024-02-29", 0, [100, 130, 98, 116, 10]));
    assert_eq!(
        points[2].bar,
        bar("2024-03-01", 0, [130, 145, 125, 142, 11])
    );
    assert_eq!(points[0].ema, [Some(116.0), None]);
    assert_eq!(points[1].ema, [Some(132.0), Some(124.0)]);
    assert_eq!(points[2].ema, [Some(142.0), Some(136.0)]);
    assert_eq!(points[0].change_pct, None);
    assert!((points[1].change_pct.unwrap() - 13.793_103_448_275_861).abs() < 1e-12);
    assert!((points[2].change_pct.unwrap() - 7.575_757_575_757_576).abs() < 1e-12);
}

#[test]
fn sparse_minutes_do_not_make_empty_bars_or_merge_dates_with_equal_bucket_starts() {
    let bars: Vec<_> = [1, 4, 5, 14, 15, 29, 30, 1439, 1439]
        .into_iter()
        .enumerate()
        .map(|(i, minute)| {
            let date = if i < 8 { "2024-02-29" } else { "2024-03-02" };
            let close = 200 + i as i64;
            bar(date, minute, [close, close, close, close, 1])
        })
        .collect();
    let series = analyze_v2("m1", &bars, &[1]).unwrap();
    assert_eq!(timeframe_ids(&series), ["m5", "m15", "m30"]);
    assert_eq!(stamps(&series[0]), [0, 5, 10, 15, 25, 30, 1435, 1435]);
    assert_eq!(stamps(&series[1]), [0, 15, 30, 1425, 1425]);
    assert_eq!(stamps(&series[2]), [0, 30, 1410, 1410]);
    let points = &series[2].points;
    assert_eq!(points[0].bar, bar("2024-02-29", 0, [200, 205, 200, 205, 6]));
    assert_eq!(
        points[2].bar,
        bar("2024-02-29", 1410, [207, 207, 207, 207, 1])
    );
    assert_eq!(
        points[3].bar,
        bar("2024-03-02", 1410, [208, 208, 208, 208, 1])
    );
}

fn date(day: usize) -> String {
    // Generate valid, strictly increasing dates without depending on a clock.
    format!(
        "{:04}-{:02}-{:02}",
        2020 + day / (28 * 12),
        day / 28 % 12 + 1,
        day % 28 + 1
    )
}

#[test]
fn native_frames_are_unchanged_and_ema_matches_v1_exactly() {
    const COUNT: usize = 54;
    let dates_by_day = |step| {
        fixture::daily(0, COUNT * step)
            .into_iter()
            .step_by(step)
            .map(|row| row.bar.date)
            .collect::<Vec<_>>()
    };
    let months = (0..COUNT)
        .map(|i| format!("{:04}-{:02}-01", 2024 + i / 12, 1 + i % 12))
        .collect();
    for (source, dates) in [
        ("mo1", months),
        ("w1", dates_by_day(7)),
        ("d1", dates_by_day(1)),
    ] {
        let bars: Vec<_> = dates
            .iter()
            .enumerate()
            .map(|(i, date)| {
                let close = 10_000 + (i * i) as i64;
                bar(date, 0, [close, close, close, close, i as i64])
            })
            .collect();
        let v1 = analyze(bars.iter().map(|bar| bar.bar.clone()).collect()).unwrap();
        let v2 = analyze_v2(source, &bars, &[50, 20]).unwrap();
        assert_eq!(timeframe_ids(&v2), [source]);
        assert_eq!(v2[0].points.len(), bars.len());
        for ((new, old), input) in v2[0].points.iter().zip(&v1).zip(&bars) {
            assert_eq!(&new.bar, input);
            assert_eq!(new.ema, [old.ema50, old.ema20]);
            assert_eq!(new.change_pct, old.change_pct);
        }
    }
}

#[test]
fn analyze_v2_rejects_repeated_native_periods_at_the_later_row() {
    for (source, dates) in [
        ("w1", ["2024-12-29", "2024-12-30", "2025-01-01"]),
        ("mo1", ["2024-01-31", "2024-02-01", "2024-02-29"]),
    ] {
        let bars = dates.map(|date| bar(date, 0, [100, 100, 100, 100, 1]));
        assert_eq!(
            analyze_v2(source, &bars, &[1]),
            Err(MultiscaleError::TimestampsNotAscending { index: 2 }),
            "{source}"
        );
    }
}

fn hourly_bars(count: usize, close: impl Fn(usize) -> i64) -> Vec<TimedBar> {
    (0..count)
        .map(|i| {
            let close = close(i);
            bar(
                &date(i / 24),
                (i % 24) as i32 * 60,
                [close, close, close, close, 0],
            )
        })
        .collect()
}

#[test]
fn period_above_byte_range_warms_up_and_equal_extreme_closes_are_ready_not_missing() {
    let bars = hourly_bars(257, |_| i64::MAX);
    let series = analyze_v2("h1", &bars, &[256, 1]).unwrap();
    let points = &series[0].points;
    let price = Some(i64::MAX as f64);
    assert!(points[..255].iter().all(|p| p.ema == [None, price]));
    assert_eq!(points[255].ema, [price, price]);
    assert_eq!(points[256].ema, [price, price]);
    assert_eq!(points[0].change_pct, None);
    assert!(points[1..].iter().all(|p| p.change_pct == Some(0.0)));
}

#[test]
fn period_one_tracks_the_close_even_after_an_extreme_price_drop() {
    let bars = hourly_bars(3, |i| [i64::MAX, 1, 2][i]);
    let series = analyze_v2("h1", &bars, &[1]).unwrap();
    assert_eq!(series[0].points[0].ema, [Some(i64::MAX as f64)]);
    assert_eq!(series[0].points[1].ema, [Some(1.0)]);
    assert_eq!(series[0].points[2].ema, [Some(2.0)]);
}

#[test]
fn full_replay_seeds_max_period_and_keeps_previous_close_before_retained_tail() {
    let bars = hourly_bars(4097, |i| 10_000 + 2 * i as i64);
    let series = analyze_v2("h1", &bars, &[4096, 1]).unwrap();
    let points = &series[0].points;
    assert_eq!(points.len(), 600);
    assert_eq!(series[1].points.len(), 600);
    assert_eq!(series[2].points.len(), 342);
    assert_eq!(points[0].bar, bars[3497]);
    assert_eq!(points[0].ema, [None, Some(16_994.0)]);
    assert_eq!(points[0].change_pct, Some(2.0 / 16_992.0 * 100.0));
    assert!(points[..598].iter().all(|p| p.ema[0].is_none()));
    assert_eq!(points[598].ema, [Some(14_095.0), Some(18_190.0)]);
    assert_eq!(points[599].ema, [Some(14_097.0), Some(18_192.0)]);
}
