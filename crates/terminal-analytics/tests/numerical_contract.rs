use terminal_analytics::{
    review_with,
    shock::{Detector, Origin, ShockInput},
    Adx, Error, Settings, NUMERICAL_CONTRACT,
};
use terminal_domain::{
    multiscale::{MultiscaleError, TimedBar},
    Bar, SeriesError,
};

const TOLERANCE: f64 = 1e-10; // Absolute; allows f64 rounding and fused updates.
const MIXED: [[i64; 4]; 12] = [
    [100, 104, 97, 101],
    [102, 109, 99, 108],
    [107, 108, 93, 95],
    [96, 110, 91, 100],   // Equal positive up/down excursions: neither DM wins.
    [100, 103, 97, 100],  // Inside bar, unchanged close.
    [112, 115, 111, 113], // Entire range gaps above the prior close.
    [108, 113, 102, 105],
    [105, 114, 103, 109],
    [109, 113, 105, 107],
    [107, 114, 104, 109],
    [109, 110, 100, 101],
    [101, 112, 101, 110],
];

fn mixed(count: usize) -> Vec<TimedBar> {
    MIXED
        .into_iter()
        .cycle()
        .take(count)
        .enumerate()
        .map(|(i, [open, high, low, close])| TimedBar {
            minute: (i % 1440) as i32,
            bar: Bar {
                date: format!("2024-01-{:02}", 1 + i / 1440),
                open,
                high,
                low,
                close,
                volume: if i % MIXED.len() == 5 { 0 } else { 100 },
            },
        })
        .collect()
}

fn settings(period: usize, ema_periods: &[usize]) -> Settings<'_> {
    Settings {
        indicator_period: period,
        ema_periods,
        ..Settings::default()
    }
}

fn near(field: &str, actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= TOLERANCE,
        "{field}: got {actual:.16}, expected {expected:.16} (absolute tolerance {TOLERANCE})"
    );
}

fn near_adx(actual: Adx, [value, plus_di, minus_di]: [f64; 3]) {
    near("ADX", actual.value, value);
    near("+DI", actual.plus_di, plus_di);
    near("-DI", actual.minus_di, minus_di);
}

// Independent exact-rational oracle from FerroChart 0.8.0's published kernels:
// first TR/DM and close delta are absent, Wilder sums seed after N moves;
// ATR/RSI use the mean of N moves, ADX the mean of N DX values.
// EMA seeds from N closes, then uses alpha=2/(N+1). DI and ADX are fractions.
const FIRST_ADX: [f64; 3] = [181.0 / 627.0, 128.0 / 347.0, 24.0 / 347.0];

#[test]
fn v2_mixed_golden_separates_ema_atr_rsi_seeds_and_adx_warmup() {
    assert_eq!(NUMERICAL_CONTRACT, "terminal.context.ferrochart-0.8.0.v2");
    let rows = mixed(8);
    let at = |n| review_with(&rows[..n], settings(3, &[3])).unwrap();
    for n in 0..3 {
        let short = at(n);
        assert_eq!(
            (short.ema[0].value, short.atr, short.rsi, short.adx),
            (None, None, None, None),
            "{n} bars"
        );
    }
    let seeded = at(3);
    assert!(seeded.atr.is_none());
    near("EMA seed", seeded.ema[0].value.unwrap(), 304.0 / 3.0);
    assert!(seeded.rsi.is_none());
    assert!(seeded.adx.is_none());
    near("ATR seed", at(4).atr.unwrap(), 44.0 / 3.0);
    near("RSI seed", at(4).rsi.unwrap(), 48.0);
    assert!(at(4).adx.is_none());
    assert!(at(5).adx.is_none());

    let ready = at(6);
    assert_eq!(ready.candle.unwrap().volume, 0);
    near("ATR", ready.atr.unwrap(), 347.0 / 27.0);
    near("RSI", ready.rsi.unwrap(), 16_500.0 / 217.0);
    near("EMA", ready.ema[0].value.unwrap(), 320.0 / 3.0);
    near_adx(ready.adx.unwrap(), FIRST_ADX);
    near_adx(
        at(8).adx.unwrap(),
        [
            528_221_627.0 / 3_626_897_175.0,
            593.0 / 2873.0,
            582.0 / 2873.0,
        ],
    );
}

#[test]
fn v2_adx_fractional_thresholds_survive_price_rescaling_and_rebasing() {
    let mut rows = mixed(9);
    for row in &mut rows {
        let b = &mut row.bar;
        // Absolute f64 prices here would collapse the small candle movements.
        for price in [&mut b.open, &mut b.high, &mut b.low, &mut b.close] {
            *price = i64::MAX - 10_000 + 37 * *price;
        }
    }
    let at = |n| review_with(&rows[..n], settings(3, &[])).unwrap();
    let first = at(6);
    near_adx(first.adx.unwrap(), FIRST_ADX);
    near("scaled ATR", first.atr.unwrap(), 37.0 * 347.0 / 27.0);
    near("unscaled RSI", first.rsi.unwrap(), 16_500.0 / 217.0);

    // A caller with UI levels 20/25 must use 0.20/0.25 against this API.
    let above = first.adx.unwrap().value;
    let between = at(7).adx.unwrap().value;
    let below = at(8).adx.unwrap().value;
    assert!(above > 0.25 && above <= 1.0);
    assert!((0.20..0.25).contains(&between));
    assert!((0.0..0.20).contains(&below));
}

#[test]
fn v2_ema_uses_ferrochart_f64_seed_at_large_prices() {
    let mut rows = mixed(3);
    let closes = [
        9_007_199_254_741_940_i64,
        9_007_199_254_742_247,
        9_007_199_254_741_756,
    ];
    for (row, close) in rows.iter_mut().zip(closes) {
        row.bar.open = close;
        row.bar.high = close + 2;
        row.bar.low = close - 2;
        row.bar.close = close;
    }
    // FerroChart converts each input to f64 before summing the seed. An exact
    // integer seed rounded only once would instead give 9_007_199_254_741_980.
    let ema = review_with(&rows, settings(3, &[3])).unwrap().ema[0].value;
    assert_eq!(ema, Some(9_007_199_254_741_982.0));
}

#[test]
fn v2_mixed_period_4096_is_ready_only_at_the_declared_bar_counts() {
    const PERIOD: usize = 4096;
    let rows = mixed(2 * PERIOD);
    let at = |n| review_with(&rows[..n], settings(PERIOD, &[PERIOD])).unwrap();
    let short = at(PERIOD - 1);
    assert_eq!(
        (short.atr, short.rsi, short.ema[0].value),
        (None, None, None)
    );
    let seeded = at(PERIOD);
    assert!(seeded.atr.is_none());
    near(
        "long EMA seed",
        seeded.ema[0].value.unwrap(),
        104.829_589_843_75,
    );
    assert!(seeded.rsi.is_none());
    let first = at(PERIOD + 1);
    near("long ATR seed", first.atr.unwrap(), 11.584_228_515_625);
    near("long RSI seed", first.rsi.unwrap(), 49.998_168_833_546_97);
    assert!(at(2 * PERIOD - 1).adx.is_none());

    // Independent Python Decimal reference (70-digit precision); repeat MIXED
    // cyclically, including the last-to-first gap; seed the first N moves,
    // then update RMA with y+(x-y)/N and Wilder sums with s-s/N+x.
    let ready = at(2 * PERIOD);
    near("long ATR", ready.atr.unwrap(), 11.584_346_639_055_928);
    near("long RSI", ready.rsi.unwrap(), 50.010_211_375_507_765);
    near(
        "long EMA",
        ready.ema[0].value.unwrap(),
        104.833_407_171_196_44,
    );
    near_adx(
        ready.adx.unwrap(),
        [
            0.069_614_171_592_618_2,
            0.143_965_807_929_864_1,
            0.165_491_516_305_186_1,
        ],
    );
}

#[test]
fn v2_sparse_stamps_and_missing_bars_do_not_impute_samples() {
    let mut rows = mixed(6);
    let settings = settings(3, &[3]);
    let expected = review_with(&rows, settings).unwrap();
    for row in &mut rows[3..] {
        row.bar.date = "2024-01-04".into();
    }
    assert_eq!(review_with(&rows, settings).unwrap(), expected);
    rows.remove(2);
    let missing = review_with(&rows, settings).unwrap();
    assert_eq!(missing.bar_count, 5);
    assert!(missing.adx.is_none());
}

#[test]
fn v2_corrected_ohlc_replays_as_a_replacement_snapshot() {
    let rows = mixed(6);
    let settings = settings(3, &[3]);
    let old = review_with(&rows, settings).unwrap();
    near_adx(old.adx.unwrap(), FIRST_ADX);
    let mut corrected = rows;
    corrected[4].bar.high = 107;
    corrected[4].bar.close = 106;
    let new = review_with(&corrected, settings).unwrap();
    assert_eq!(new.bar_count, old.bar_count);
    // Corrected TRs [10,15,19,10,9] and +DM [5,0,0,0,8].
    // This is replay, not streaming revision ingestion.
    near("corrected ATR", new.atr.unwrap(), 317.0 / 27.0);
    near("corrected RSI", new.rsi.unwrap(), 14_700.0 / 199.0);
    near("corrected EMA", new.ema[0].value.unwrap(), 649.0 / 6.0);
    near_adx(
        new.adx.unwrap(),
        [245.0 / 957.0, 92.0 / 317.0, 24.0 / 317.0],
    );
}

#[test]
fn v2_period_limits_and_integral_ohlcv_are_validated_at_the_public_boundary() {
    let rows = mixed(4);
    let min = review_with(&rows, settings(2, &[1])).unwrap();
    assert_eq!(min.ema[0].value, Some(100.0));
    assert!(min.adx.is_some());
    let periods: Vec<_> = (1..=17).collect();
    assert_eq!(
        review_with(&rows, settings(2, &periods[..16]))
            .unwrap()
            .ema
            .len(),
        16
    );
    for invalid in [
        settings(1, &[]),
        settings(4097, &[]),
        settings(2, &[0]),
        settings(2, &[4097]),
        settings(2, &[3, 3]),
        settings(2, &periods),
    ] {
        assert!(
            matches!(review_with(&rows, invalid), Err(Error::Invalid(_))),
            "{invalid:?}"
        );
    }

    for (open, volume, expected) in [
        (0, 100, SeriesError::NonPositivePrice { index: 1 }),
        (110, 100, SeriesError::InconsistentOhlc { index: 1 }),
        (102, -1, SeriesError::NegativeVolume { index: 1 }),
    ] {
        let mut malformed = [rows[0].clone(), rows[1].clone()];
        malformed[1].bar.open = open;
        malformed[1].bar.volume = volume;
        match review_with(&malformed, settings(2, &[])) {
            Err(Error::Bars(MultiscaleError::Bar(error))) => assert_eq!(error, expected),
            other => panic!("expected {expected:?}; got {other:?}"),
        }
    }
}

#[test]
fn v2_float_baseline_distinguishes_unavailable_invalid_and_overflow() {
    // The detector takes a real f64 baseline (for example ATR). Candle OHLCV
    // cannot represent NaN/Inf. A valid zero baseline is not a usable divisor.
    let mut detector = Detector::new(0.5, 2.0, 4.0, 5).unwrap();
    let mut observe = |prior_scale| {
        detector.observe(ShockInput {
            available_at: 20,
            origin: Origin::Comparable,
            last: 113,
            confirmed_reference: 100,
            prior_scale,
        })
    };
    for unavailable in [None, Some(0.0)] {
        assert_eq!(observe(unavailable).unwrap().normalized_move, None);
    }
    for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(observe(Some(invalid)), Err(Error::Invalid(_))));
    }
    assert!(matches!(
        observe(Some(f64::MIN_POSITIVE)),
        Err(Error::Numerical(_))
    ));
    assert_eq!(observe(Some(5.0)).unwrap().normalized_move, Some(2.6));
}
