use terminal_domain::{validate_daily_bars, Bar, SeriesError, MAX_BARS};

fn bar(date: &str) -> Bar {
    Bar {
        date: date.into(),
        open: 100,
        high: 120,
        low: 90,
        close: 110,
        volume: 0,
    }
}

#[test]
fn accepts_ordered_calendar_dates_with_gaps_and_zero_volume() {
    let bars = [
        bar("0001-01-01"),
        bar("2000-02-29"),
        bar("2024-02-29"),
        bar("2024-03-04"),
        bar("9999-12-31"),
    ];
    assert_eq!(validate_daily_bars(&bars), Ok(()));
    assert_eq!(validate_daily_bars(&[]), Ok(()));
}

#[test]
fn rejects_malformed_and_impossible_dates() {
    for date in [
        "",
        "0000-01-01",
        "1900-02-29",
        "2025-02-29",
        "2024-04-31",
        "2024-00-15",
        "2024-01-00",
        "2024-13-01",
        "2024-01-32",
        "2024-2-29",
        "2024/02/29",
        "2024-02-29T00:00:00",
        "2024-02-ñ",
        "２０２４-02-29",
    ] {
        assert_eq!(
            validate_daily_bars(&[bar("0001-01-01"), bar(date)]),
            Err(SeriesError::InvalidDate { index: 1 }),
            "{date:?}"
        );
    }
}

#[test]
fn rejects_duplicate_and_descending_dates() {
    for date in ["2024-03-04", "2024-03-01"] {
        assert_eq!(
            validate_daily_bars(&[bar("2024-03-04"), bar(date)]),
            Err(SeriesError::DatesNotAscending { index: 1 })
        );
    }
}

#[test]
fn rejects_nonpositive_prices_in_every_price_field() {
    let valid = bar("2024-03-04");
    let invalid = [
        Bar {
            open: 0,
            ..valid.clone()
        },
        Bar {
            high: -1,
            ..valid.clone()
        },
        Bar {
            low: i64::MIN,
            ..valid.clone()
        },
        Bar { close: 0, ..valid },
    ];
    for row in invalid {
        assert_eq!(
            validate_daily_bars(&[bar("2024-03-01"), row]),
            Err(SeriesError::NonPositivePrice { index: 1 })
        );
    }
}

#[test]
fn rejects_ohlc_that_do_not_enclose_open_and_close_and_negative_volume() {
    let valid = bar("2024-03-04");
    for row in [
        Bar {
            low: 101,
            ..valid.clone()
        },
        Bar {
            high: 109,
            ..valid.clone()
        },
        Bar {
            open: 110,
            close: 100,
            low: 101,
            ..valid.clone()
        },
        Bar {
            open: 110,
            close: 100,
            high: 109,
            ..valid.clone()
        },
    ] {
        assert_eq!(
            validate_daily_bars(&[row]),
            Err(SeriesError::InconsistentOhlc { index: 0 })
        );
    }
    assert_eq!(
        validate_daily_bars(&[Bar {
            volume: -1,
            ..valid
        }]),
        Err(SeriesError::NegativeVolume { index: 0 })
    );
}

#[test]
fn enforces_cap_before_inspecting_rows() {
    let mut bars: Vec<_> = (0..MAX_BARS)
        .map(|index| {
            let year = 2024 + index / (12 * 28);
            let month = 1 + index / 28 % 12;
            let day = 1 + index % 28;
            bar(&format!("{year:04}-{month:02}-{day:02}"))
        })
        .collect();
    assert_eq!(validate_daily_bars(&bars), Ok(()));
    bars.push(bar("invalid"));
    assert_eq!(
        validate_daily_bars(&bars),
        Err(SeriesError::TooManyBars {
            count: 601,
            limit: 600,
        })
    );
}
