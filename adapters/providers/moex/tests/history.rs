use chrono::{DateTime, FixedOffset};
use std::{collections::VecDeque, num::NonZeroUsize, sync::Mutex};
use terminal_data::{coverage::*, identity::*, provider::*};
use terminal_provider_moex::*;

// Public ISS request: /iss/engines/stock/markets/shares/boards/TQBR/securities/SBER/
// candles.json?from=2025-03-10&till=2025-03-12&interval=24&iss.meta=off.
const CAPTURE: &str = include_str!("fixtures/sber-tqbr-daily.json");
fn label(s: &str) -> Label {
    Label::new(s).unwrap()
}
fn utc(s: &str) -> i64 {
    DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}

struct Fixtures(Mutex<VecDeque<(usize, ReadResponse)>>);

impl ReadTransport for Fixtures {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        let (offset, response) = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected request");
        assert_eq!(request.path_and_query, format!("/iss/engines/stock/markets/shares/boards/TQBR/securities/SBER/candles.json?from=2025-03-10&till=2025-03-12&interval=24&start={offset}&iss.meta=off"));
        assert!(request.connection.credential_reference.is_none());
        Ok(response)
    }
}

fn setup(
    responses: Vec<(usize, u16, String)>,
    second_board: bool,
) -> (Moex<Fixtures>, HistoryRequest) {
    let start = utc("2025-03-10T00:00:00+03:00");
    let scope = StreamScope {
        connection: label("free"),
        stream: label("candles"),
        epoch: 1,
        mapping_version: 3,
    };
    let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", "moex.iss").unwrap();
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: label("equity-moscow"),
        version: 1,
    });
    let range = TimeRange::new(start, start + 3 * 86_400).unwrap();
    let request = HistoryRequest::new(
        series.clone(),
        scope.clone(),
        range,
        (0..3)
            .map(|d| TimeRange::new(start + d * 86_400, start + (d + 1) * 86_400).unwrap())
            .collect(),
    )
    .unwrap();
    let listing = HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: label("moex.iss"),
            instrument: series.shape.instrument.clone(),
            symbol: label("SBER"),
            version: 3,
            valid: range,
        },
        shape: series.shape,
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Unknown,
            storage: Entitlement::Unknown,
            freshness: Freshness::Delayed { seconds: 900 },
            available_range: Some(range),
            basis: label("fixture-profile"),
        },
        native: IssListing {
            engine: label("stock"),
            market: label("shares"),
            candle_interval: 24,
            market_offset: FixedOffset::east_opt(10_800).unwrap(),
        },
    };
    let mut listings = vec![listing.clone()];
    if second_board {
        let mut alternate = listing;
        alternate.mapping.instrument.board = label("SMAL");
        alternate.shape.instrument.board = label("SMAL");
        listings.push(alternate);
    }
    let transport = Fixtures(Mutex::new(
        responses
            .into_iter()
            .map(|(offset, status, body)| {
                (
                    offset,
                    ReadResponse {
                        status,
                        body,
                        retry_after_seconds: Some(12),
                        received_at: range.end() + 3600,
                    },
                )
            })
            .collect(),
    ));
    let moex = Moex::new(
        Connection {
            id: scope.connection,
            endpoint_profile: label("iss-public"),
            credential_reference: None,
            quota_scope: None,
        },
        listings,
        transport,
        FinalityPolicy::CalendarElapsed {
            settlement_grace_seconds: 900,
        },
    )
    .unwrap();
    (moex, request)
}

struct Memory(Backfill);
impl BackfillStore for Memory {
    type Error = ();
    fn commit_ingested(&mut self, previous: &Backfill, next: &Backfill) -> Result<(), ()> {
        assert_eq!(&self.0, previous);
        self.0 = next.clone();
        Ok(())
    }
    fn commit_applied(&mut self, previous: &Backfill, next: &Backfill) -> Result<(), ()> {
        self.commit_ingested(previous, next)
    }
}

#[test]
fn actual_iss_history_needs_terminal_probe_and_preserves_delay() {
    let mut empty: serde_json::Value = serde_json::from_str(CAPTURE).unwrap();
    empty["candles"]["data"] = serde_json::json!([]);
    let (api, request) = setup(
        vec![(0, 200, CAPTURE.into()), (3, 200, empty.to_string())],
        true,
    );
    assert_eq!(api.health(), Health::Unverified);
    assert!(
        matches!(api.resolve_instrument(&label("SBER"), request.range().start()), Err(ProviderError::Ambiguous(v)) if v.len() == 2)
    );
    let first = api.get_history(&request, None).unwrap();
    assert_eq!(first.candles[0].values.close, "317.57".parse().unwrap());
    assert_eq!(
        first.candles[0].provenance.source_end,
        Some(request.slots()[0].end() - 4)
    );
    assert_eq!(
        first.candles[0].provenance.freshness,
        Freshness::Delayed { seconds: 900 }
    );
    assert_eq!(first.end, PageEnd::Next(label("3")));
    assert_eq!(api.health(), Health::Available);
    assert_eq!(
        api.describe_capabilities(request.series(), request.range().start())
            .capabilities[0]
            .freshness,
        Freshness::Delayed { seconds: 900 }
    );
    let mut state = Backfill::new(
        request.clone(),
        NonZeroUsize::new(4).unwrap(),
        NonZeroUsize::new(50).unwrap(),
    );
    let mut store = Memory(state.clone());
    state.ingest(&mut store, first).unwrap();
    assert!(!state.coverage().complete());
    let final_page = api.get_history(&request, state.next_cursor()).unwrap();
    state.ingest(&mut store, final_page).unwrap();
    assert!(state.coverage().complete());
    assert!(matches!(
        api.open_subscription(request.series()),
        Err(ProviderError::Unsupported(Operation::Push))
    ));
}

#[test]
fn reordered_named_columns_work_but_truncated_cursor_and_quota_are_not_success() {
    let mut body: serde_json::Value = serde_json::from_str(CAPTURE).unwrap();
    body["candles"]["columns"]
        .as_array_mut()
        .unwrap()
        .swap(0, 6);
    for row in body["candles"]["data"].as_array_mut().unwrap() {
        row.as_array_mut().unwrap().swap(0, 6);
    }
    let reordered = body.to_string();
    body["candles.cursor"] =
        serde_json::json!({ "columns": ["TOTAL", "PAGESIZE", "INDEX"], "data": [[4, 4, 0]] });
    let (api, request) = setup(
        vec![
            (0, 200, reordered),
            (0, 200, body.to_string()),
            (0, 429, String::new()),
        ],
        false,
    );
    assert_eq!(
        api.get_history(&request, None).unwrap().candles[0]
            .values
            .open,
        "316.98".parse().unwrap()
    );
    assert!(matches!(
        api.get_history(&request, None),
        Err(ProviderError::InvalidResponse(_))
    ));
    assert_eq!(
        api.get_history(&request, None),
        Err(ProviderError::Quota {
            retry_after_seconds: Some(12)
        })
    );
    assert_eq!(
        api.health(),
        Health::RateLimited {
            retry_after_seconds: Some(12)
        }
    );
}
