//! Deterministic fixtures shared by the acceptance tests and research_report.
use terminal_analytics::macro_context::{Change, Interval, Series, SeriesKey};
use terminal_domain::{multiscale::TimedBar, Bar};
use terminal_research::evaluation::{Fold, Plan};
use terminal_research::hypotheses::{
    ema_dataset, macro_dataset, Definition, EmaRule, MacroRule, ObservedBar,
};
use terminal_research::{Dataset, Error, Scope};

pub fn key(name: &str) -> SeriesKey {
    SeriesKey {
        instrument: name.into(),
        series: format!("{name}/m1"),
        lineage: "synthetic/v1".into(),
    }
}

fn scope(definition: Definition) -> Scope {
    Scope {
        target: key("target"),
        timeframe: "m1".into(),
        calendar_revision: "market/v1".into(),
        regime: "fixture".into(),
        definition,
    }
}

pub const FOLDS: [Fold; 2] = [
    Fold {
        train_from: 0,
        calibrate_from: 60,
        test_from: 90,
        test_until: 120,
    },
    Fold {
        train_from: 30,
        calibrate_from: 120,
        test_from: 150,
        test_until: 180,
    },
];

pub fn plan(folds: &[Fold]) -> Plan<'_> {
    Plan {
        folds,
        gap: 2,
        as_of: 200,
        min_train: 25,
        min_calibration: 15,
        min_test: 15,
        min_test_per_direction: 5,
        min_brier_gain: 0.02,
        min_effect: 0.4,
    }
}

pub fn late_label_plan() -> Plan<'static> {
    Plan {
        as_of: 181,
        ..plan(&FOLDS)
    }
}

pub const MACRO_SNAPSHOT_AS_OF: i64 = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MacroCase {
    Aligned,
    Reverse,
    LateLabel,
}

pub fn macro_fixture(case: MacroCase) -> Dataset {
    macro_fixture_with_target(case, Change::Fraction, 1000).unwrap()
}

pub fn macro_fixture_with_target(
    case: MacroCase,
    target_change: Change,
    target_base: i64,
) -> Result<Dataset, Error> {
    let rule = MacroRule {
        factor: key("DXY"),
        factor_change: Change::Fraction,
        target_change,
        lag: 1,
        max_age: 0,
        target_span: 1,
        threshold: if target_change == Change::Absolute {
            1.0
        } else {
            0.001
        },
        inverse: false,
    };
    let scope = scope(Definition::MacroLeadLag(rule.clone()));
    let make = |is_target: bool| {
        (0..190)
            .map(|start| {
                let opposite = is_target && case != MacroCase::Reverse;
                let signed_move = if (start % 2 == 0) ^ opposite { 20 } else { -20 };
                let available_at = match (is_target, start) {
                    (true, 5) => 80, // Too late for the first training partition.
                    (true, 160) if case == MacroCase::LateLabel => 195,
                    (false, 13) => 16, // Never permitted into the feature at t=14.
                    _ => start + 1,
                };
                let from = if is_target { target_base } else { 1000 };
                Interval {
                    start,
                    end: start + 1,
                    available_at,
                    from,
                    to: from + signed_move,
                }
            })
            .collect::<Vec<_>>()
    };
    let factor = make(false);
    let target = make(true);
    let target_key = scope.target.clone();
    let name = match case {
        MacroCase::Aligned => "macro-aligned",
        MacroCase::Reverse => "macro-reverse",
        MacroCase::LateLabel => "macro-late-label",
    };
    macro_dataset(
        scope,
        format!("{name}-v1/{target_change:?}/{target_base}"),
        Series {
            key: &target_key,
            intervals: &target,
            change: target_change,
        },
        Series {
            key: &rule.factor,
            intervals: &factor,
            change: rule.factor_change,
        },
        MACRO_SNAPSHOT_AS_OF,
    )
}

pub fn ema_rows(prices: &[(i64, i64, i64)]) -> Vec<TimedBar> {
    prices
        .iter()
        .enumerate()
        .map(|(i, &(close, high, low))| TimedBar {
            bar: Bar {
                date: "2026-09-10".into(),
                open: close,
                close,
                high,
                low,
                volume: 100,
            },
            minute: i as i32,
        })
        .collect()
}

pub fn observe(rows: &[TimedBar]) -> Vec<ObservedBar<'_>> {
    rows.iter()
        .enumerate()
        .map(|(i, row)| ObservedBar {
            row,
            start_at: i as i64,
            event_at: i as i64 + 1,
            available_at: i as i64 + 1,
        })
        .collect()
}

pub const EMA_SHORT_RULE: EmaRule = EmaRule {
    period: 2,
    zone: 0,
    rearm_bars: 1,
    horizon_bars: 1,
};

pub fn ema_short_rows() -> Vec<TimedBar> {
    ema_rows(&[
        (100, 101, 99),
        (100, 101, 99),
        (110, 111, 109),
        (108, 110, 105),
        (115, 116, 114),
        (110, 118, 108),
        (112, 115, 111),
    ])
}

pub fn ema_short_dataset(bars: &[ObservedBar<'_>]) -> Result<Dataset, Error> {
    ema_dataset(
        scope(Definition::EmaTest(EMA_SHORT_RULE)),
        "ema-short-v1".into(),
        bars,
    )
}

pub fn ema_rejected_fixture() -> Result<Dataset, Error> {
    let episode = [
        (90, 91, 89),    // Reset the approach side.
        (110, 111, 109), // Clear above before first contact.
        (105, 112, 104), // Contact EMA at 110 and close through it.
        (107, 108, 106), // Failed first hold at 107; rearm above EMA at 105.
        (109, 111, 106), // Retest EMA at 107 without closing below it.
        (110, 111, 109), // Held repeat.
    ];
    let mut prices = vec![(100, 101, 99)];
    for _ in 0..32 {
        prices.extend(episode);
    }
    let rows = ema_rows(&prices);
    let rule = EmaRule {
        period: 1,
        ..EMA_SHORT_RULE
    };
    ema_dataset(
        scope(Definition::EmaTest(rule)),
        "ema-negative-control-v1".into(),
        &observe(&rows),
    )
}

pub fn ema_rejected_plan() -> Plan<'static> {
    Plan {
        min_train: 12,
        min_calibration: 6,
        min_test: 6,
        min_test_per_direction: 3,
        ..plan(&FOLDS)
    }
}
