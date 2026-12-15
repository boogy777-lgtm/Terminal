use terminal_analytics::{
    review_with,
    shock::{Detector, Origin, ShockInput},
    Adx, Error, Settings, NUMERICAL_CONTRACT,
};
use terminal_domain::{
    multiscale::{MultiscaleError, TimedBar},
    Bar, SeriesError,
};

// S49 / terminal.context.v1 uses pinned Yata 0.7.0. Check the effective type
// without reading manifests or using Yata to calculate the reference values.
const _: yata::core::PeriodType = 0_u32;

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

// Exact Python Fraction reference for the mixed fixture, independent of Rust
// and Yata: with q=1-1/N, smooth k updates as q^k*seed + (1-q)*sum(q^(k-j)*x_j)
// for j=1..k. First six TRs [7,10,15,19,6,15]; +DM [5,0,0,0,12] and -DM
// [0,6,0,0,0] after the first bar. RMA seeds: TR=7, DM=ADX=0; DI=DM/TR,
// DX=abs(+DM_smooth - -DM_smooth)/(+DM_smooth + -DM_smooth), or 0 at zero sum.
// ATR/RSI seed the first N ranges/deltas by mean; EMA uses q=1-2/(N+1).
const FIRST_ADX: [f64; 3] = [230_369.0 / 508_599.0, 1052.0 / 2967.0, 48.0 / 989.0];

#[test]
fn v1_mixed_golden_separates_ema_atr_rsi_seeds_and_adx_warmup() {
    assert_eq!(NUMERICAL_CONTRACT, "terminal.context.v1");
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
    near("ATR seed", seeded.atr.unwrap(), 32.0 / 3.0);
    near("EMA seed", seeded.ema[0].value.unwrap(), 304.0 / 3.0);
    assert!(seeded.rsi.is_none());
    assert!(seeded.adx.is_none());
    near("RSI seed", at(4).rsi.unwrap(), 48.0);
    assert!(at(4).adx.is_none());
    assert!(at(5).adx.is_none());

    let ready = at(6);
    assert_eq!(ready.candle.unwrap().volume, 0);
    near("ATR", ready.atr.unwrap(), 997.0 / 81.0);
    near("RSI", ready.rsi.unwrap(), 16_500.0 / 217.0);
    near("EMA", ready.ema[0].value.unwrap(), 320.0 / 3.0);
    near_adx(ready.adx.unwrap(), FIRST_ADX);
    near_adx(
        at(8).adx.unwrap(),
        [0.219_753_497_306_253_1, 4937.0 / 25_233.0, 1650.0 / 8411.0],
    );
}

#[test]
fn v1_adx_fractional_thresholds_survive_price_rescaling_and_rebasing() {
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
    near("scaled ATR", first.atr.unwrap(), 37.0 * 997.0 / 81.0);
    near("unscaled RSI", first.rsi.unwrap(), 16_500.0 / 217.0);

    // A caller with UI levels 20/25 must use 0.20/0.25 against this API.
    let above = first.adx.unwrap().value;
    let between = at(8).adx.unwrap().value;
    let below = at(9).adx.unwrap().value;
    assert!(above > 0.25 && above <= 1.0);
    assert!((0.20..0.25).contains(&between));
    assert!((0.0..0.20).contains(&below));
}

#[test]
fn v1_mixed_period_4096_is_ready_only_at_the_declared_bar_counts() {
    const PERIOD: usize = 4096;
    let rows = mixed(2 * PERIOD);
    let at = |n| review_with(&rows[..n], settings(PERIOD, &[PERIOD])).unwrap();
    let short = at(PERIOD - 1);
    assert_eq!(
        (short.atr, short.rsi, short.ema[0].value),
        (None, None, None)
    );
    let seeded = at(PERIOD);
    near("long ATR seed", seeded.atr.unwrap(), 11.584_472_656_25);
    near(
        "long EMA seed",
        seeded.ema[0].value.unwrap(),
        104.829_589_843_75,
    );
    assert!(seeded.rsi.is_none());
    assert!(at(PERIOD + 1).rsi.is_some());
    assert!(at(2 * PERIOD - 1).adx.is_none());

    // Independent Python Decimal reference (70-digit precision); repeat MIXED
    // cyclically, including the last-to-first gap; use the stated seeds and
    // y=(1-1/N)*y+x/N for RMA (no Yata or Runtime output in the oracle).
    let ready = at(2 * PERIOD);
    near("long ATR", ready.atr.unwrap(), 11.583_934_837_507_146);
    near("long RSI", ready.rsi.unwrap(), 50.010_211_375_507_765);
    near(
        "long EMA",
        ready.ema[0].value.unwrap(),
        104.833_407_171_196_44,
    );
    near_adx(
        ready.adx.unwrap(),
        [
            0.060_137_967_182_859_166,
            0.131_524_420_602_407_8,
            0.151_199_801_999_431_4,
        ],
    );
}

#[test]
fn v1_sparse_stamps_and_missing_bars_do_not_impute_samples() {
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
fn v1_corrected_ohlc_replays_as_a_replacement_snapshot() {
    let rows = mixed(6);
    let settings = settings(3, &[3]);
    let old = review_with(&rows, settings).unwrap();
    near_adx(old.adx.unwrap(), FIRST_ADX);
    let mut corrected = rows;
    corrected[4].bar.high = 107;
    corrected[4].bar.close = 106;
    let new = review_with(&corrected, settings).unwrap();
    assert_eq!(new.bar_count, old.bar_count);
    // Same exact-rational oracle, with corrected TRs [7,10,15,19,10,9]
    // and +DM [5,0,0,0,8]. This is replay, not streaming revision ingestion.
    near("corrected ATR", new.atr.unwrap(), 907.0 / 81.0);
    near_adx(
        new.adx.unwrap(),
        [78_451.0 / 185_409.0, 728.0 / 2697.0, 48.0 / 899.0],
    );
}

#[test]
fn v1_period_limits_and_integral_ohlcv_are_validated_at_the_public_boundary() {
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
fn v1_float_baseline_distinguishes_unavailable_invalid_and_overflow() {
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
