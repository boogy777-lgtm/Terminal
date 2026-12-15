use terminal_ffi::{analyze_v2, AnalyzeV2Error as Error, BarV2};

fn bar(date: &str, minute: i32) -> BarV2 {
    BarV2 {
        date: date.into(),
        minute,
        open: 100,
        high: 100,
        low: 100,
        close: 100,
        volume: 1,
    }
}

#[test]
fn v2_wire_preserves_bars_period_slots_and_empty_series() {
    let input = bar("2024-02-29", 0);
    let series = analyze_v2("d1".into(), vec![input.clone()], vec![4096, 1, 21]).unwrap();
    assert_eq!(series.len(), 1);
    assert_eq!(series[0].timeframe, "d1");
    let point = &series[0].points[0];
    assert_eq!(point.bar, input);
    assert_eq!(point.ema, [None, Some(100.0), None]);
    assert_eq!(point.change_pct, None);

    let series = analyze_v2("h1".into(), vec![], vec![9]).unwrap();
    assert_eq!(
        series
            .iter()
            .map(|s| s.timeframe.as_str())
            .collect::<Vec<_>>(),
        ["h1", "h4", "h12"]
    );
    assert!(series.iter().all(|s| s.points.is_empty()));
}

#[test]
fn v2_period_and_source_errors_include_the_invalid_input() {
    assert_eq!(
        analyze_v2("H1".into(), vec![], vec![1]),
        Err(Error::UnknownSource {
            source: "H1".into()
        })
    );
    for (periods, count) in [(vec![], 0), ((1..=17).collect(), 17)] {
        assert_eq!(
            analyze_v2("d1".into(), vec![], periods),
            Err(Error::InvalidPeriodCount { count, limit: 16 })
        );
    }
    for period in [-1, 0, 4097] {
        assert_eq!(
            analyze_v2("d1".into(), vec![], vec![20, period]),
            Err(Error::InvalidPeriod { index: 1, period })
        );
    }
    assert_eq!(
        analyze_v2("d1".into(), vec![], vec![1, 256, 1]),
        Err(Error::DuplicatePeriod {
            index: 2,
            period: 1
        })
    );
}

#[test]
fn v2_rejects_bad_calendar_time_alignment_and_nonascending_timestamps() {
    assert_eq!(
        analyze_v2("d1".into(), vec![bar("2023-02-29", 0)], vec![1]),
        Err(Error::InvalidDate { index: 0 })
    );
    for minute in [-1, 1440] {
        assert_eq!(
            analyze_v2("m1".into(), vec![bar("2024-02-29", minute)], vec![1]),
            Err(Error::InvalidMinute { index: 0, minute })
        );
    }
    for (source, minute, alignment) in [
        ("h1", 61, 60),
        ("mo1", 60, 1440),
        ("w1", 60, 1440),
        ("d1", 60, 1440),
    ] {
        assert_eq!(
            analyze_v2(source.into(), vec![bar("2024-02-29", minute)], vec![1]),
            Err(Error::MisalignedMinute {
                index: 0,
                minute,
                alignment
            })
        );
    }
    for last in [
        bar("2024-02-29", 60),
        bar("2024-02-29", 0),
        bar("2024-02-28", 1439),
    ] {
        assert_eq!(
            analyze_v2("m1".into(), vec![bar("2024-02-29", 60), last], vec![1]),
            Err(Error::TimestampsNotAscending { index: 1 })
        );
    }
}

#[test]
fn v2_checks_shared_ohlcv_rules_and_reports_aggregation_overflow() {
    let input = bar("2024-02-29", 0);
    for (bad, expected) in [
        (
            BarV2 {
                close: 0,
                ..input.clone()
            },
            Error::NonPositivePrice { index: 0 },
        ),
        (
            BarV2 {
                low: 101,
                ..input.clone()
            },
            Error::InconsistentOhlc { index: 0 },
        ),
        (
            BarV2 {
                volume: -1,
                ..input.clone()
            },
            Error::NegativeVolume { index: 0 },
        ),
    ] {
        assert_eq!(analyze_v2("m1".into(), vec![bad], vec![1]), Err(expected));
    }
    // These are in different m5 buckets but the same m15 bucket.
    let huge = BarV2 {
        volume: i64::MAX,
        ..input
    };
    let next = bar("2024-02-29", 5);
    assert_eq!(
        analyze_v2("m1".into(), vec![huge.clone(), next], vec![1]),
        Err(Error::VolumeOverflow {
            index: 1,
            timeframe: "m15".into()
        })
    );
    let next = bar("2024-03-01", 0);
    assert!(analyze_v2("m1".into(), vec![huge, next], vec![1]).is_ok());
}

#[test]
fn v2_accepts_both_exact_caps_and_checks_bar_count_before_validating_rows() {
    let bars = (0..16_384)
        .map(|i| bar(&format!("2024-01-{:02}", i / 1440 + 1), i % 1440))
        .collect();
    let series = analyze_v2("m1".into(), bars, (1..=16).collect()).unwrap();
    assert_eq!(series[0].points.len(), 600);
    assert_eq!(series[0].points.last().unwrap().ema, vec![Some(100.0); 16]);

    let bars = vec![bar("bad-date", -1); 16_385];
    assert_eq!(
        analyze_v2("d1".into(), bars, vec![1]),
        Err(Error::TooManyBars {
            count: 16_385,
            limit: 16_384
        })
    );
}
