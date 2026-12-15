//! REG-03, round 8. Rust 1.100.1, yata 0.7.0; portable (verified on Windows).
//! Repro: cargo test --locked --offline -p terminal-analytics -j 2

use std::num::NonZeroU32;
use terminal_analytics::{Finalized, PivotKind, Settings, Structure};
use terminal_domain::identity::{
    Adjustment, Label, PriceUnit, QuantityUnit, Resolution, SeriesId, Versioned,
};
use terminal_domain::{multiscale::TimedBar, Bar};

fn label(s: &str) -> Label {
    Label::new(s).unwrap()
}

fn series(provider: &str, seconds: u32) -> SeriesId {
    let mut id = SeriesId::stock("MOEX", "TQBR", "TEST", provider).unwrap();
    id.shape.price_unit = PriceUnit::Currency(label("RUB"));
    id.shape.quantity_unit = QuantityUnit::Shares;
    id.shape.adjustment = Adjustment::Raw;
    id.shape.resolution = Resolution::Seconds(NonZeroU32::new(seconds).unwrap());
    id.shape.calendar = Some(Versioned {
        id: label("TQBR"),
        version: 1,
    });
    id
}

fn bars(last_close: i64) -> [TimedBar; 5] {
    let ohlc = [
        (99, 103, 100),
        (102, 110, 106),
        (101, 107, 104),
        (100, 105, 101),
        (102, 108, last_close),
    ];
    std::array::from_fn(|i| {
        let (low, high, close) = ohlc[i];
        TimedBar {
            minute: 600 + 5 * i as i32,
            bar: Bar {
                date: "2026-12-15".into(),
                open: close,
                high,
                low,
                close,
                volume: 1,
            },
        }
    })
}

fn settings() -> Settings<'static> {
    Settings {
        ema_periods: &[1, 200],
        pivot_radius: 1,
        ..Settings::default()
    }
}

#[test]
fn groups_actual_levels_by_shared_facts_not_timeframe_and_respects_the_decision_cut() {
    let fast = series("A", 60);
    let rollup = series("A-rollup", 300);
    let other = series("B", 300);
    let r1 = label("r1");
    let r2 = label("r2");
    let prices = bars(102);
    let corrected = bars(107);
    let ids = ["1", "2", "3", "4", "5"].map(label);
    let build = |input, roots, revision, as_of, data: &[TimedBar], delay| {
        let rows: Vec<_> = data
            .iter()
            .zip(&ids)
            .enumerate()
            .map(|(i, (bar, id))| {
                (
                    Finalized {
                        bar,
                        available_at: 5 * (i as i64 + 1) + delay,
                    },
                    [(roots, id); 2],
                )
            })
            .collect();
        let rows: Vec<_> = rows
            .iter()
            .map(|(bar, facts)| (*bar, facts.as_slice()))
            .collect();
        Structure::confluence_input((input, revision, as_of), &rows, settings()).unwrap()
    };
    let inputs = [
        build(&rollup, &fast, &r1, 30, &prices, 5),
        build(&other, &other, &r1, 30, &prices, 5),
        build(&fast, &fast, &r1, 20, &prices, 0),
        build(&fast, &fast, &r1, 25, &prices, 0),
        build(&fast, &fast, &r1, 25, &prices, 0),
        build(&fast, &fast, &r2, 40, &corrected, 15),
    ];
    let at = |decision| Structure::confluence(decision, 100.0..=102.5, &inputs).unwrap();

    assert!(at(19).is_empty());
    let early = at(20);
    assert!(!early[0].has_all_kinds());
    let early = &early[0].contexts[0];
    assert_eq!(early.ema[0].value, Some(101.0));
    assert_eq!(early.input.facts().count(), 4);
    assert!(early.fibonacci.is_empty() && early.historical.is_empty());

    let confirmed = at(25);
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].contexts.len(), 1);
    assert!(confirmed[0].has_all_kinds());
    let matched = &confirmed[0].contexts[0];
    assert_eq!(matched.input.origin(), (&fast, &r1, 25));
    assert_eq!(matched.input.facts().count(), 5);
    assert_eq!(matched.ema.len(), 1); // EMA200 is not ready.
    assert_eq!(
        (matched.ema[0].period, matched.ema[0].value),
        (1, Some(102.0))
    );
    assert_eq!(matched.fibonacci.len(), 1);
    assert_eq!(matched.fibonacci[0].ratio, 0.236);
    assert!((matched.fibonacci[0].price - 102.36).abs() < 1e-10);
    assert_eq!(matched.historical.len(), 1);
    let low = matched.historical[0].pivot;
    assert_eq!(
        (low.kind, low.price, low.confirmed_at_index),
        (PivotKind::Low, 100, 4)
    );
    assert_eq!(matched.impulse.unwrap().1, low);

    let grouped = at(30);
    assert_eq!(grouped.len(), 2);
    let shared = grouped.iter().find(|g| g.contexts.len() == 2).unwrap();
    assert!(shared.contexts.iter().any(|m| m.input.origin().0 == &fast));
    assert!(shared
        .contexts
        .iter()
        .any(|m| m.input.origin().0 == &rollup));
    let separate = grouped.iter().find(|g| g.contexts.len() == 1).unwrap();
    assert_eq!(separate.contexts[0].input.origin().0, &other);

    let revised = at(40);
    let current_fast: Vec<_> = revised
        .iter()
        .flat_map(|g| &g.contexts)
        .filter(|m| m.input.origin().0 == &fast)
        .collect();
    assert_eq!(current_fast.len(), 1);
    assert_eq!(current_fast[0].input.origin(), (&fast, &r2, 40));
    assert!(current_fast[0].ema.is_empty());
}

#[test]
fn rejects_invalid_bands_missing_facts_and_ambiguous_visible_revisions() {
    for band in [f64::NAN..=2.0, 0.0..=f64::INFINITY, 2.0..=1.0] {
        assert!(Structure::confluence(0, band, &[]).is_err());
    }
    let input = series("A", 60);
    let revision = label("r1");
    let other_revision = label("r2");
    let key = label("record");
    let data = bars(102);
    let finalized = Finalized {
        bar: &data[0],
        available_at: 5,
    };
    assert!(
        Structure::confluence_input((&input, &revision, 5), &[(finalized, &[])], settings())
            .is_err()
    );

    let roots = [(&input, &key)];
    let snapshots = [&revision, &other_revision].map(|r| {
        Structure::confluence_input((&input, r, 5), &[(finalized, &roots)], settings()).unwrap()
    });
    assert!(Structure::confluence(4, 100.0..=100.0, &snapshots)
        .unwrap()
        .is_empty());
    assert!(Structure::confluence(5, 100.0..=100.0, &snapshots).is_err());
}
