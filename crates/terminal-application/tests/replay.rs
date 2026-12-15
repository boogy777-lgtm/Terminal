use terminal_application::analyze;
use terminal_domain::{Bar, SeriesError};

fn bars(closes: impl IntoIterator<Item = i64>) -> Vec<Bar> {
    closes
        .into_iter()
        .enumerate()
        .map(|(index, close)| Bar {
            date: format!("2024-{:02}-{:02}", 1 + index / 28, 1 + index % 28),
            open: close,
            high: close,
            low: close,
            close,
            volume: 0,
        })
        .collect()
}

fn close_to(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("expected a value after warmup");
    assert!(
        (actual - expected).abs() <= 1e-10,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn ema_warmup_seed_and_update_match_golden_prices() {
    let input = bars((10_001..=10_050).chain([10_150]));
    let points = analyze(input.clone()).unwrap();

    assert!(points.iter().map(|point| &point.bar).eq(input.iter()));
    assert!(points[..19].iter().all(|point| point.ema20.is_none()));
    assert!(points[..49].iter().all(|point| point.ema50.is_none()));
    close_to(points[19].ema20, 10_010.5);
    close_to(points[20].ema20, 10_011.5);
    close_to(points[49].ema50, 10_025.5);
    close_to(points[50].ema20, 10_050.928_571_428_57);
    close_to(points[50].ema50, 10_030.382_352_941_177);

    assert_eq!(points, analyze(input).unwrap());
    assert!(analyze(bars([10_150])).unwrap()[0].ema20.is_none());
}

#[test]
fn daily_change_uses_previous_supplied_close_across_gaps() {
    let mut input = bars([10_000, 12_500, 10_000, 10_000]);
    input[1].date = "2024-01-08".into();
    input[2].date = "2024-01-10".into();
    input[3].date = "2024-02-01".into();

    let points = analyze(input).unwrap();
    assert_eq!(points[0].change_pct, None);
    close_to(points[1].change_pct, 25.0);
    close_to(points[2].change_pct, -20.0);
    close_to(points[3].change_pct, 0.0);
}

#[test]
fn extreme_prices_do_not_overflow_or_lose_the_sign_of_a_one_unit_change() {
    let input = bars(std::iter::repeat_n(i64::MAX - 1, 50).chain([i64::MAX, 1, i64::MAX]));
    let points = analyze(input).unwrap();
    assert_eq!(points[19].ema20, Some((i64::MAX - 1) as f64));
    assert_eq!(points[49].ema50, Some((i64::MAX - 1) as f64));
    assert!(points[50].change_pct.unwrap() > 0.0);
    close_to(points[51].change_pct, -100.0);
    assert!(points[52].change_pct.unwrap().is_finite());
    assert!(points[52].ema50.unwrap().is_finite());
}

#[test]
fn empty_replay_is_a_no_op_and_invalid_replay_fails_the_batch() {
    assert!(analyze(vec![]).unwrap().is_empty());
    let mut input = bars([10_000, 11_000]);
    input[1].volume = -1;
    assert_eq!(
        analyze(input),
        Err(SeriesError::NegativeVolume { index: 1 })
    );
}
