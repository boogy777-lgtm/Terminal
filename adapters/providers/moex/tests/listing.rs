use chrono::FixedOffset;
use std::sync::{Arc, Mutex};
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};
use terminal_provider_moex::{IssListing, Moex};

fn label(s: &str) -> Label {
    Label::new(s).unwrap()
}

fn range(start: i64, end: i64) -> TimeRange {
    TimeRange::new(start, end).unwrap()
}

fn listing(
    board: &str,
    engine: &str,
    market: &str,
    valid: TimeRange,
) -> HistoryListing<IssListing> {
    let mut series = SeriesId::stock("MOEX", board, "SBER", "moex.iss").unwrap();
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: label("moscow"),
        version: 1,
    });
    HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: label("moex.iss"),
            instrument: series.shape.instrument.clone(),
            symbol: label("SBER"),
            version: 1,
            valid,
        },
        shape: series.shape,
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Granted,
            freshness: Freshness::Historical,
            storage: Entitlement::Unknown,
            available_range: Some(range(0, 1000)),
            basis: label("test"),
        },
        native: IssListing {
            engine: label(engine),
            market: label(market),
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

fn api(listings: Vec<HistoryListing<IssListing>>) -> (Moex<Capture>, Capture) {
    let capture = Capture::default();
    let api = Moex::new(
        Connection {
            id: label("free"),
            endpoint_profile: label("public"),
            credential_reference: None,
            quota_scope: None,
        },
        listings,
        capture.clone(),
        FinalityPolicy::Unconfirmed,
    )
    .unwrap();
    (api, capture)
}

fn series(listing: &HistoryListing<IssListing>) -> SeriesId {
    SeriesId {
        shape: listing.shape.clone(),
        source: SeriesSource::Provider(label("moex.iss")),
    }
}

fn request(listing: &HistoryListing<IssListing>, requested: TimeRange) -> HistoryRequest {
    HistoryRequest::new(
        series(listing),
        StreamScope {
            connection: label("free"),
            stream: label("candles"),
            epoch: 1,
            mapping_version: listing.mapping.version,
        },
        requested,
        vec![],
    )
    .unwrap()
}

#[test]
fn mox01_secids_resolve_all_boards_and_lifetime_boundaries() {
    let main = listing("TQBR", "stock", "shares", range(100, 200));
    let auction = listing("TQOD", "stock", "shares", range(100, 200));
    let other = listing("SMAL", "stock", "shares", range(100, 200));
    let (api, _) = api(vec![main.clone(), auction, other]);
    assert_eq!(
        api.resolve_instrument(&label("SBER"), 99),
        Err(ProviderError::NotFound)
    );
    assert!(matches!(
        api.resolve_instrument(&label("SBER"), 100),
        Err(ProviderError::Ambiguous(c)) if c.len() == 3
    ));
    assert_eq!(
        api.resolve_instrument(&label("SBER"), 200),
        Err(ProviderError::NotFound)
    );
    assert!(matches!(
        api.open_subscription(&series(&main)),
        Err(ProviderError::Unsupported(Operation::Push))
    ));
}

#[test]
fn mox01_engine_and_market_are_part_of_address_even_if_mapping_is_identical() {
    let main = listing("TQBR", "stock", "shares", range(100, 200));
    for (engine, market) in [("futures", "shares"), ("stock", "bonds")] {
        let alternate = listing("TQBR", engine, market, range(100, 200));
        let (api, capture) = api(vec![main.clone(), alternate]);
        assert!(matches!(
            api.resolve_instrument(&label("SBER"), 150),
            Err(ProviderError::Ambiguous(c)) if c.len() == 2
        ));
        assert!(matches!(
            api.get_history(&request(&main, range(110, 190)), None),
            Err(ProviderError::Ambiguous(c)) if c.len() == 2
        ));
        assert!(api
            .describe_capabilities(&series(&main), 150)
            .capabilities
            .is_empty());
        assert!(capture.0.lock().unwrap().is_empty());
    }
}

#[test]
fn mox01_partial_overlap_is_not_hidden_by_one_covering_listing() {
    let main = listing("TQBR", "stock", "shares", range(100, 300));
    let alternate = listing("TQBR", "stock", "bonds", range(150, 200));
    let (api, capture) = api(vec![main.clone(), alternate]);
    assert!(matches!(
        api.get_history(&request(&main, range(100, 250)), None),
        Err(ProviderError::Ambiguous(c)) if c.len() == 2
    ));
    assert!(capture.0.lock().unwrap().is_empty());
    assert_eq!(
        api.describe_capabilities(&series(&main), 120).capabilities[0].available_range,
        None
    );
    assert_eq!(
        api.get_history(&request(&main, range(100, 150)), None),
        Err(ProviderError::Unavailable)
    );
    assert_eq!(capture.0.lock().unwrap().len(), 1);
}

#[test]
fn mox01_repeated_address_for_different_resolutions_is_one_listing() {
    let main = listing("TQBR", "stock", "shares", range(100, 200));
    let mut another_resolution = main.clone();
    another_resolution.shape.resolution =
        Resolution::Seconds(std::num::NonZeroU32::new(60).unwrap());
    another_resolution.native.candle_interval = 1;
    let (api, _) = api(vec![main.clone(), another_resolution]);
    assert_eq!(
        api.resolve_instrument(&label("SBER"), 150),
        Ok(main.mapping)
    );
}

#[test]
fn mox01_non_default_engine_and_market_are_routed_without_substitution() {
    let future = listing("RFUD", "futures", "forts", range(100, 200));
    let (api, capture) = api(vec![future.clone()]);
    assert_eq!(
        api.get_history(&request(&future, range(100, 200)), None),
        Err(ProviderError::Unavailable)
    );
    assert!(capture.0.lock().unwrap()[0]
        .contains("/engines/futures/markets/forts/boards/RFUD/securities/SBER/"));
}

#[test]
fn mox01_board_and_symbol_changes_cannot_be_spanned() {
    let before = listing("TQBR", "stock", "shares", range(100, 200));
    let after_board = listing("SMAL", "stock", "shares", range(200, 300));
    let mut after_symbol = listing("TQBR", "stock", "shares", range(200, 300));
    after_symbol.mapping.symbol = label("SBER_NEW");
    let (api, capture) = api(vec![before.clone(), after_board, after_symbol]);
    assert_eq!(
        api.resolve_instrument(&label("SBER"), 199).unwrap(),
        before.mapping
    );
    assert_eq!(
        api.resolve_instrument(&label("SBER"), 200)
            .unwrap()
            .instrument
            .board,
        label("SMAL")
    );
    assert_eq!(
        api.get_history(&request(&before, range(150, 250)), None),
        Err(ProviderError::NotFound)
    );
    assert_eq!(
        api.get_history(&request(&before, range(0, 100)), None),
        Err(ProviderError::NotFound)
    );
    assert!(capture.0.lock().unwrap().is_empty());
}

#[test]
fn mox01_explicit_board_routes_and_advertised_range_is_bounded() {
    let main = listing("TQBR", "stock", "shares", range(100, 200));
    let auction = listing("TQOD", "stock", "shares", range(100, 200));
    let (api, capture) = api(vec![main.clone(), auction.clone()]);
    for candidate in [&main, &auction] {
        assert_eq!(
            api.describe_capabilities(&series(candidate), 100)
                .capabilities[0]
                .available_range,
            Some(range(100, 200))
        );
        assert!(api
            .describe_capabilities(&series(candidate), 200)
            .capabilities
            .is_empty());
        assert_eq!(
            api.get_history(&request(candidate, range(100, 200)), None),
            Err(ProviderError::Unavailable)
        );
    }
    let paths = capture.0.lock().unwrap();
    assert!(paths[0].contains("/engines/stock/markets/shares/boards/TQBR/securities/SBER/"));
    assert!(paths[1].contains("/engines/stock/markets/shares/boards/TQOD/securities/SBER/"));
}
