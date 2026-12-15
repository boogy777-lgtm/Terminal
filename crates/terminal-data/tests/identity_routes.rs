//! AT-11/44, round 8, Windows x64, Rust 1.100.1, dependency-free market fixtures.
//! `cargo test --offline --locked -p terminal-data -j 2 --test identity_routes`

use std::collections::BTreeMap;
use terminal_data::{
    coverage::{Backfill, CoverageError, HistoryRequest},
    identity::*,
    provider::*,
    route::*,
};

fn label(value: &str) -> Label {
    Label::new(value).unwrap()
}

fn versioned(id: &str) -> Versioned {
    Versioned {
        id: label(id),
        version: 1,
    }
}

fn series(provider: &str) -> SeriesId {
    let mut id = SeriesId::stock("ALPHA", "MAIN", "ABC", provider).unwrap();
    id.shape.calendar = Some(versioned("session"));
    id.shape.price_unit = PriceUnit::Currency(label("USD"));
    id.shape.quantity_unit = QuantityUnit::NotApplicable;
    id.shape.adjustment = Adjustment::Raw;
    id.shape.resolution = Resolution::Seconds(60.try_into().unwrap());
    id
}

fn dimensions(id: &SeriesId) -> [(&'static str, SeriesId); 4] {
    let [mut board, mut venue, mut basis, mut adjustment] = std::array::from_fn(|_| id.clone());
    board.shape.instrument.board = label("ALT");
    venue.shape.instrument.venue = label("BETA");
    basis.shape.price_basis = PriceBasis::Mid;
    adjustment.shape.adjustment = Adjustment::CorporateActions(versioned("split"));
    [
        ("board", board),
        ("venue", venue),
        ("basis", basis),
        ("adjustment", adjustment),
    ]
}

fn binding(series: &SeriesId) -> Binding {
    let SeriesSource::Provider(connection) = &series.source else {
        panic!("fixture requires a provider source");
    };
    Binding {
        series: series.clone(),
        connection: connection.clone(),
    }
}

fn route(history: &SeriesId, current: &SeriesId) -> DataRoute {
    DataRoute {
        name: label("bars"),
        composition: versioned("stitched"),
        metadata: None,
        history: binding(history),
        current: binding(current),
        context: None,
        require_realtime: true,
    }
}

fn overlap() -> TimeRange {
    TimeRange::new(0, 60).unwrap()
}

fn request(series: SeriesId) -> Result<HistoryRequest, CoverageError> {
    let scope = StreamScope {
        connection: binding(&series).connection,
        stream: label("minute"),
        epoch: 1,
        mapping_version: 1,
    };
    HistoryRequest::new(series, scope, overlap(), vec![overlap()])
}

fn covered(series: &SeriesId) -> Backfill {
    let request = request(series.clone()).unwrap();
    let scope = request.scope().clone();
    let price = "10.25".parse().unwrap();
    let page = HistoryPage {
        series: series.clone(),
        scope: scope.clone(),
        requested: overlap(),
        cursor: None,
        end: PageEnd::End(Terminator::UnpaginatedResponse),
        candles: vec![Candle {
            slot: overlap(),
            values: Ohlcv {
                open: price,
                high: price,
                low: price,
                close: price,
                volume: Decimal::ZERO,
            },
            finality: Finality::Final,
            provenance: Provenance {
                scope,
                native_id: label("same-native-bar"),
                native_revision: Some(1),
                observed_at: 61,
                source_time: Some(0),
                source_end: Some(60),
                freshness: Freshness::Historical,
            },
        }],
    };
    let one = 1.try_into().unwrap();
    Backfill::restore(request, one, one, [page], 1).unwrap()
}

fn realtime(series: &SeriesId) -> CapabilitySnapshot {
    CapabilitySnapshot {
        series: series.clone(),
        connection: binding(series).connection,
        checked_at: 61,
        capabilities: vec![Capability {
            operation: Operation::Poll,
            freshness: Freshness::Realtime,
            entitlement: Entitlement::Granted,
            storage: Entitlement::Granted,
            available_range: Some(overlap()),
            basis: label("fixture"),
        }],
    }
}

#[test]
fn series_keys_isolate_six_products_and_compositions_in_external_state() {
    let base = series("source");
    // Keep every other field identical so unrelated differences cannot mask a key collision.
    let underlying = Box::new(base.shape.instrument.clone());
    let expiry = TradingDate::new("2028-02-29").unwrap();
    let products = [
        Product::Stock,
        Product::Fx {
            base: label("ABC"),
            quote: label("USD"),
        },
        Product::CryptoSpot {
            base: label("ABC"),
            quote: label("USD"),
        },
        Product::Future {
            underlying: underlying.clone(),
            expiry: expiry.clone(),
            settlement: Settlement::Cash,
        },
        Product::Index,
        Product::Option {
            underlying,
            expiry,
            strike: "10.25".parse().unwrap(),
            side: OptionSide::Call,
            settlement: Settlement::Cash,
        },
    ];
    let ids: Vec<_> = products
        .into_iter()
        .map(|product| {
            let mut id = base.clone();
            id.shape.instrument.product = product;
            id
        })
        .chain(dimensions(&base).map(|(_, id)| id))
        .collect();
    let composed: Vec<_> = ids.iter().map(|id| route(id, id).output_series()).collect();
    let mut state = BTreeMap::new();
    for (cursor, id) in ids.iter().chain(&composed).enumerate() {
        assert_eq!(
            state.insert(id.key(), cursor),
            None,
            "cache key reused for {id:?}"
        );
    }
    for (cursor, id) in ids.iter().chain(&composed).enumerate() {
        assert_eq!(
            state.get(&id.key()),
            Some(&cursor),
            "state overwritten for {id:?}"
        );
    }
}

#[test]
fn identical_candles_cannot_join_different_board_venue_basis_or_adjustment() {
    let history_id = series("archive");
    let current_id = series("realtime");
    let history = covered(&history_id);
    let current = covered(&current_id);
    let expected = route(&history_id, &current_id);
    let mut active = RoutedSeries::activate(
        expected.clone(),
        &realtime(&current_id),
        &history,
        &current,
        overlap(),
    )
    .unwrap();
    for (field, id) in dimensions(&current_id) {
        let wrong = covered(&id);
        assert_eq!(
            history.candles().next().unwrap().values,
            wrong.candles().next().unwrap().values
        );
        assert_eq!(
            compare_overlap(&history, &wrong, overlap()),
            Err(RouteError::IncompatibleShape),
            "{field}"
        );
        assert_eq!(
            route(&history_id, &id).verify_handoff(&history, &wrong, overlap()),
            Err(RouteError::IncompatibleShape),
            "{field}"
        );
        assert_eq!(
            expected.verify_handoff(&history, &wrong, overlap()),
            Err(RouteError::BindingMismatch),
            "{field}"
        );
        let change = CurrentReplacement {
            capability: &realtime(&id),
            previous: &current,
            replacement: &wrong,
            overlap: overlap(),
            reason: label("fixture"),
            changed_at: 62,
        };
        assert_eq!(
            active.replace_current(binding(&id), change),
            Err(RouteError::IncompatibleShape),
            "{field}"
        );
        assert_eq!(active.route(), &expected, "{field}");
        assert_eq!(active.epoch(), 0, "{field}");
        assert!(active.lineage().is_empty(), "{field}");
    }
}

#[test]
fn candle_routes_require_a_price_basis_and_unit_but_not_volume() {
    let mut index = series("index");
    index.shape.instrument.product = Product::Index;
    index.shape.price_basis = PriceBasis::Index;
    index.shape.price_unit = PriceUnit::IndexPoints;
    let bars = covered(&index);
    assert_eq!(
        route(&index, &index)
            .verify_handoff(&bars, &bars, overlap())
            .unwrap()
            .bars,
        1
    );

    let mut no_basis = index.clone();
    no_basis.shape.price_basis = PriceBasis::NotApplicable;
    index.shape.price_unit = PriceUnit::NotApplicable;
    for invalid in [no_basis, index] {
        assert_eq!(
            request(invalid.clone()),
            Err(CoverageError::InvalidSource),
            "{invalid:?}"
        );
        assert_eq!(
            route(&invalid, &invalid).validate(),
            Err(RouteError::IncompatibleShape),
            "{invalid:?}"
        );
    }
}
