//! INS-01/03: real MOEX adapter and typed catalog, offline.
//! cargo test --offline --locked -j2 -p terminal-provider-moex --test catalog
use chrono::FixedOffset;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use terminal_data::{
    catalog::{admit_provider_range, CatalogActivation, CatalogRoutedSeries, ModelEvidence},
    coverage::{Backfill, HistoryRequest},
    identity::{catalog::*, *},
    provider::*,
    route::{Binding, DataRoute},
};
use terminal_provider_moex::{IssListing, Moex};

fn l(s: &str) -> Label {
    Label::new(s).unwrap()
}

#[derive(Clone, Default)]
struct Pages(Arc<Mutex<Vec<String>>>);
impl ReadTransport for Pages {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        self.0.lock().unwrap().push(request.path_and_query.clone());
        let rows = if request.path_and_query.contains("start=0") {
            r#"[[25,12.5,"1970-01-01 00:00:59",13,12,12.25,"1970-01-01 00:00:00"]]"#
        } else {
            "[]"
        };
        Ok(ReadResponse {
            status: 200,
            retry_after_seconds: None,
            received_at: 1_000,
            body: format!(
                r#"{{"candles":{{"columns":["volume","open","end","high","low","close","begin"],"data":{rows}}}}}"#
            ),
        })
    }
}

#[test]
fn moex_catalog_ingests_spot_and_future_with_native_units_and_pagination() {
    let mut spot = series("A");
    spot.shape.resolution = Resolution::Seconds(60.try_into().unwrap());
    let mut future = spot.clone();
    future.shape.instrument.board = l("FUT");
    future.shape.instrument.product = Product::Future {
        underlying: Box::new(spot.shape.instrument.clone()),
        expiry: TradingDate::new("2028-03-01").unwrap(),
        settlement: Settlement::Cash,
    };
    future.shape.quantity_unit = QuantityUnit::Contracts;
    let stock_listing = listing(&spot, "OLD", r(-100, 100));
    let mut future_listing = listing(&future, "FUT1", r(-100, 100));
    future_listing.native.engine = l("futures");
    future_listing.native.market = l("forts");
    let mut future_terms = item(&future);
    future_terms.terms.contract_size = Some("10".parse().unwrap());
    future_terms.quantity_unit = QuantityUnit::Contracts;
    let mut catalog = Catalog::default();
    catalog.insert_instrument(item(&spot)).unwrap();
    catalog.insert_instrument(future_terms).unwrap();
    for row in [&stock_listing, &future_listing] {
        catalog.insert_mapping(row.mapping.clone()).unwrap();
        let mut live_mapping = row.mapping.clone();
        live_mapping.provider = l("test-live");
        catalog.insert_mapping(live_mapping).unwrap();
    }
    let connection = Connection {
        id: l("free"),
        endpoint_profile: l("public"),
        credential_reference: None,
        quota_scope: None,
    };
    let mut mislabeled = future_listing.clone();
    mislabeled.shape.quantity_unit = QuantityUnit::Shares;
    assert!(matches!(
        Moex::new_with_catalog(
            connection.clone(),
            vec![mislabeled],
            Pages::default(),
            FinalityPolicy::Unconfirmed,
            catalog.clone()
        ),
        Err(ProviderError::InvalidRequest(_))
    ));
    let transport = Pages::default();
    let provider = Moex::new_with_catalog(
        connection,
        vec![stock_listing, future_listing],
        transport.clone(),
        FinalityPolicy::CalendarElapsed {
            settlement_grace_seconds: 0,
        },
        catalog.clone(),
    )
    .unwrap();
    for (series, expected_unit) in [
        (spot, QuantityUnit::Shares),
        (future, QuantityUnit::Contracts),
    ] {
        let scope = StreamScope {
            connection: l("free"),
            stream: l("minute"),
            epoch: 7,
            mapping_version: 1,
        };
        let request =
            HistoryRequest::new(series.clone(), scope.clone(), r(0, 60), vec![r(0, 60)]).unwrap();
        let first = provider.get_history(&request, None).unwrap();
        assert_eq!(first.end, PageEnd::Next(l("1")));
        assert_eq!(first.series.shape.quantity_unit, expected_unit);
        assert_eq!(first.candles[0].values.volume, "25".parse().unwrap());
        assert_eq!(first.candles[0].provenance.scope, scope);
        assert_eq!(first.candles[0].finality, Finality::Final);
        let last = provider.get_history(&request, Some(&l("1"))).unwrap();
        assert_eq!(last.end, PageEnd::End(Terminator::EmptyOffsetProbe));
        let coverage = Backfill::restore(
            request.clone(),
            2.try_into().unwrap(),
            1.try_into().unwrap(),
            [first.clone(), last.clone()],
            0,
        )
        .unwrap();
        assert!(coverage.coverage().complete());
        assert_eq!(coverage.request().series(), &series);
        // Feed the actual decoded MOEX history into the production handoff.
        // The second source is a separately identified offline live fixture.
        let mut live_series = series.clone();
        live_series.source = SeriesSource::Provider(l("test-live"));
        let mut live_scope = request.scope().clone();
        live_scope.epoch = 8;
        let live_request = HistoryRequest::new(
            live_series.clone(),
            live_scope.clone(),
            r(0, 60),
            vec![r(0, 60)],
        )
        .unwrap();
        let mut live_first = first;
        live_first.series = live_series.clone();
        live_first.scope = live_scope.clone();
        for candle in &mut live_first.candles {
            candle.provenance.scope = live_scope.clone();
            candle.provenance.freshness = Freshness::Realtime;
        }
        let mut live_last = last;
        live_last.series = live_series.clone();
        live_last.scope = live_scope;
        let live = Backfill::restore(
            live_request,
            2.try_into().unwrap(),
            1.try_into().unwrap(),
            [live_first, live_last],
            0,
        )
        .unwrap();
        let current = CapabilitySnapshot {
            series: live_series.clone(),
            connection: l("free"),
            checked_at: 61,
            capabilities: vec![Capability {
                operation: Operation::Poll,
                entitlement: Entitlement::Granted,
                freshness: Freshness::Realtime,
                storage: Entitlement::Granted,
                available_range: Some(r(0, 60)),
                basis: l("fixture"),
            }],
        };
        let model = InputRequirement {
            shape: series.shape.clone(),
            operation: Operation::Poll,
            history: None,
            warmup_bars: 1,
            required: true,
            require_realtime: true,
        };
        let route = DataRoute {
            name: l("handoff"),
            composition: v("join"),
            metadata: None,
            history: Binding {
                series: series.clone(),
                connection: l("free"),
            },
            current: Binding {
                series: live_series,
                connection: l("free"),
            },
            context: None,
            require_realtime: true,
        };
        let admitted = CatalogRoutedSeries::activate(
            catalog.clone(),
            model,
            CatalogActivation {
                route,
                current: &current,
                history: &coverage,
                live: &live,
                overlap: r(0, 60),
                model_evidence: ModelEvidence {
                    verified_bars: 1,
                    compatible_checkpoint: false,
                },
            },
        )
        .unwrap();
        assert_eq!(admitted.provenance()[0].mapping.provider, l("moex.iss"));
        assert_eq!(admitted.provenance()[1].mapping.provider, l("test-live"));
        assert_eq!(
            admitted.route().route().output_series().shape.quantity_unit,
            expected_unit
        );
    }
    let paths = transport.0.lock().unwrap();
    assert_eq!(paths.len(), 4);
    assert!(paths
        .iter()
        .any(|p| p.contains("/stock/markets/shares/boards/A/securities/OLD/")));
    assert!(paths
        .iter()
        .any(|p| p.contains("/futures/markets/forts/boards/FUT/securities/FUT1/")));
}
fn r(a: i64, b: i64) -> TimeRange {
    TimeRange::new(a, b).unwrap()
}
fn v(s: &str) -> Versioned {
    Versioned {
        id: l(s),
        version: 1,
    }
}
fn series(board: &str) -> SeriesId {
    let mut s = SeriesId::stock("MOEX", board, "stable-id", "moex.iss").unwrap();
    s.shape.price_unit = PriceUnit::Currency(l("RUB"));
    s.shape.quantity_unit = QuantityUnit::Shares;
    s.shape.calendar = Some(v("moscow"));
    s.shape.adjustment = Adjustment::Raw;
    s
}
fn item(s: &SeriesId) -> CatalogInstrument {
    CatalogInstrument {
        terms: InstrumentTerms {
            instrument: s.shape.instrument.clone(),
            display_symbol: l("SBER"),
            base: None,
            quote: l("RUB"),
            calendar: v("moscow"),
            price_step: "0.01".parse().unwrap(),
            quantity_step: "1".parse().unwrap(),
            contract_size: None,
        },
        price_unit: PriceUnit::Currency(l("RUB")),
        quantity_unit: QuantityUnit::Shares,
        fields: HashMap::new(),
    }
}
fn listing(s: &SeriesId, symbol: &str, valid: TimeRange) -> HistoryListing<IssListing> {
    HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: l("moex.iss"),
            instrument: s.shape.instrument.clone(),
            symbol: l(symbol),
            version: 1,
            valid,
        },
        shape: s.shape.clone(),
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Granted,
            freshness: Freshness::Historical,
            storage: Entitlement::Unknown,
            available_range: Some(valid),
            basis: l("fixture"),
        },
        native: IssListing {
            engine: l("stock"),
            market: l("shares"),
            candle_interval: 24,
            market_offset: FixedOffset::east_opt(0).unwrap(),
        },
    }
}
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);
impl ReadTransport for Capture {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        self.0.lock().unwrap().push(request.path_and_query.clone());
        Err(ProviderError::Unavailable)
    }
}

#[test]
fn moex_catalog_maps_historical_secids_and_never_joins_boards() {
    let s = series("TQBR");
    let other = series("TQOD");
    let listings = vec![
        listing(&s, "OLD", r(0, 100)),
        listing(&s, "SBER", r(100, 200)),
        listing(&other, "SBER", r(100, 200)),
    ];
    let mut catalog = Catalog::default();
    catalog.insert_instrument(item(&s)).unwrap();
    catalog.insert_instrument(item(&other)).unwrap();
    for listing in &listings {
        catalog.insert_mapping(listing.mapping.clone()).unwrap();
    }
    let capture = Capture::default();
    let provider = Moex::new_with_catalog(
        Connection {
            id: l("free"),
            endpoint_profile: l("public"),
            credential_reference: None,
            quota_scope: None,
        },
        listings,
        capture.clone(),
        FinalityPolicy::Unconfirmed,
        catalog.clone(),
    )
    .unwrap();
    assert!(
        matches!(provider.resolve_instrument(&l("SBER"), 100), Err(ProviderError::Ambiguous(items)) if items.len() == 2)
    );
    let mapping = provider.resolve_instrument(&l("OLD"), 99).unwrap();
    assert_eq!(
        catalog.resolve(&l("moex.iss"), &l("OLD"), 1, 99),
        vec![&mapping]
    );
    let scope = StreamScope {
        connection: l("free"),
        stream: l("day"),
        epoch: 1,
        mapping_version: 1,
    };
    assert!(admit_provider_range(&catalog, &s, &scope, &l("OLD"), r(90, 100)).is_ok());
    assert!(admit_provider_range(&catalog, &s, &scope, &l("OLD"), r(90, 101)).is_err());
    let cross = HistoryRequest::new(s.clone(), scope.clone(), r(90, 101), vec![]).unwrap();
    assert!(provider.get_history(&cross, None).is_err());
    let mut wrong_version = scope.clone();
    wrong_version.mapping_version = 2;
    let wrong = HistoryRequest::new(s.clone(), wrong_version, r(90, 100), vec![]).unwrap();
    assert!(provider.get_history(&wrong, None).is_err());
    assert!(capture.0.lock().unwrap().is_empty());
    let request = HistoryRequest::new(s, scope, r(90, 100), vec![]).unwrap();
    assert_eq!(
        provider.get_history(&request, None),
        Err(ProviderError::Unavailable)
    );
    let paths = capture.0.lock().unwrap();
    assert_eq!(paths.len(), 1);
    assert!(paths[0].contains("/boards/TQBR/securities/OLD/"));
}

#[test]
fn moex_catalog_rejects_one_native_address_claimed_by_distinct_instruments() {
    let a = series("A");
    let mut b = a.clone();
    b.shape.instrument.code = l("different-stable-id");
    b.shape.instrument.product = Product::Etf;
    let first = listing(&a, "SHARED", r(0, 100));
    let second = listing(&b, "SHARED", r(0, 100));
    let mut c = Catalog::default();
    c.insert_instrument(item(&a)).unwrap();
    c.insert_instrument(item(&b)).unwrap();
    c.insert_mapping(first.mapping.clone()).unwrap();
    c.insert_mapping(second.mapping.clone()).unwrap();
    let transport = Capture::default();
    let result = Moex::new_with_catalog(
        Connection {
            id: l("free"),
            endpoint_profile: l("public"),
            credential_reference: None,
            quota_scope: None,
        },
        vec![first, second],
        transport.clone(),
        FinalityPolicy::Unconfirmed,
        c,
    );
    assert!(matches!(result, Err(ProviderError::Ambiguous(items)) if items.len() == 2));
    assert!(transport.0.lock().unwrap().is_empty());
}
