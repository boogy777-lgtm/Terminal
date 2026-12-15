use chrono::DateTime;
use std::{collections::VecDeque, sync::Mutex};
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};
use terminal_provider_finam::*;

// Constructed against https://api.finam.ru/docs/rest/#marketdataservice_bars,
// not captured from a credentialed Finam request.
const DOC_SHAPE: &str = include_str!("fixtures/bars-rest-v1.json");
fn label(s: &str) -> Label {
    Label::new(s).unwrap()
}

struct Fixture(Mutex<VecDeque<ReadResponse>>);
impl ReadTransport for Fixture {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        assert_eq!(request.path_and_query, "/v1/instruments/SBER%40MISX/bars?timeframe=TIME_FRAME_H1&interval.start_time=2026-11-10T07%3A00%3A00Z&interval.end_time=2026-11-10T09%3A00%3A00Z");
        assert_eq!(
            request.connection.credential_reference,
            Some(label("test-ref"))
        );
        Ok(self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request"))
    }
}

fn setup(pages: Vec<(u16, String)>, reference: bool) -> (Finam<Fixture>, HistoryRequest) {
    let start = DateTime::parse_from_rfc3339("2026-11-10T07:00:00Z")
        .unwrap()
        .timestamp();
    let range = TimeRange::new(start, start + 7200).unwrap();
    let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", "finam.trade").unwrap();
    series.shape.resolution = Resolution::Seconds(3600.try_into().unwrap());
    series.shape.calendar = Some(Versioned {
        id: label("equity-moscow"),
        version: 1,
    });
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    let scope = StreamScope {
        connection: label("personal"),
        stream: label("bars"),
        epoch: 0,
        mapping_version: 1,
    };
    let req = HistoryRequest::new(
        series.clone(),
        scope.clone(),
        range,
        vec![
            TimeRange::new(start, start + 3600).unwrap(),
            TimeRange::new(start + 3600, range.end()).unwrap(),
        ],
    )
    .unwrap();
    let profiles = vec![HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: label("finam.trade"),
            instrument: series.shape.instrument.clone(),
            symbol: label("SBER@MISX"),
            version: 1,
            valid: range,
        },
        shape: series.shape,
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Unknown,
            storage: Entitlement::Unknown,
            freshness: Freshness::Historical,
            available_range: Some(range),
            basis: label("rest-v1"),
        },
        native: Timeframe::H1,
    }];
    let connection = Connection {
        id: scope.connection,
        endpoint_profile: label("trade-rest"),
        credential_reference: reference.then(|| label("test-ref")),
        quota_scope: Some(label("principal-history")),
    };
    let pages = Fixture(Mutex::new(
        pages
            .into_iter()
            .map(|(status, body)| ReadResponse {
                status,
                body,
                received_at: range.end() + 1800,
                retry_after_seconds: None,
            })
            .collect(),
    ));
    (
        Finam::new(
            connection,
            profiles,
            pages,
            FinalityPolicy::CalendarElapsed {
                settlement_grace_seconds: 0,
            },
        )
        .unwrap(),
        req,
    )
}

#[test]
fn documented_rest_shape_exact_and_snapshot_not_final() {
    let (api, req) = setup(vec![(200, DOC_SHAPE.into())], true);
    assert_eq!(api.health(), Health::Unverified);
    let page = api.get_history(&req, None).unwrap();
    assert_eq!(page.end, PageEnd::End(Terminator::UnpaginatedResponse));
    assert_eq!(
        page.candles[0].values.close,
        "310.000000000000000001".parse().unwrap()
    );
    assert_eq!(page.candles[0].finality, Finality::Final);
    assert_eq!(page.candles[1].finality, Finality::Provisional);
    assert_eq!(Timeframe::Month.documented_depth_days(), 1825);
    assert_eq!(api.health(), Health::Available);
    assert!(matches!(
        api.open_subscription(req.series()),
        Err(ProviderError::Unsupported(Operation::Push))
    ));
}

#[test]
fn missing_credentials_expiry_symbol_mismatch_and_incomplete_row_survive_boundary() {
    let (missing, req) = setup(Vec::new(), false);
    assert_eq!(
        missing.get_history(&req, None),
        Err(ProviderError::AuthRequired)
    );
    let wrong_symbol = DOC_SHAPE.replace("SBER@MISX", "GAZP@MISX");
    let mut incomplete: serde_json::Value = serde_json::from_str(DOC_SHAPE).unwrap();
    incomplete["bars"][0]
        .as_object_mut()
        .unwrap()
        .remove("volume");
    let (api, req) = setup(
        vec![
            (200, wrong_symbol),
            (200, incomplete.to_string()),
            (401, String::new()),
        ],
        true,
    );
    for _ in 0..2 {
        assert!(matches!(
            api.get_history(&req, None),
            Err(ProviderError::InvalidResponse(_))
        ));
    }
    assert_eq!(
        api.get_history(&req, None),
        Err(ProviderError::AuthRequired)
    );
    assert_eq!(api.health(), Health::AuthRequired);
    assert_eq!(
        api.describe_capabilities(req.series(), req.range().start())
            .capabilities[0]
            .entitlement,
        Entitlement::AuthRequired
    );
}
