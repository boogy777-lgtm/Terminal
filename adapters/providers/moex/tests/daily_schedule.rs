use chrono::DateTime;
use serde_json::{json, Value};
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use terminal_data::{coverage::*, identity::*, provider::*};
use terminal_provider_moex::{DailyHistoryError, PreparedDaily};

const CAPTURE: &str = include_str!("fixtures/sber-tqbr-daily.json");

fn timestamp(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value).unwrap().timestamp()
}

fn clock(value: &str) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(timestamp(value) as u64)
}

#[derive(Clone)]
struct Fixture {
    calls: Arc<Mutex<Vec<String>>>,
    metadata: Value,
    candles: Value,
    received_at: i64,
}

impl Fixture {
    fn new() -> Self {
        let mut candles: Value = serde_json::from_str(CAPTURE).unwrap();
        candles["candles.cursor"] =
            json!({"columns": ["INDEX", "TOTAL", "PAGESIZE"], "data": [[0, 3, 3]]});
        Self {
            calls: Default::default(),
            metadata: json!({"securities": {
                "columns": ["SECID", "BOARDID", "MINSTEP", "LOTSIZE", "CURRENCYID", "SECTYPE"],
                "data": [["SBER", "TQBR", 0.01, 1, "SUR", "1"]]
            }}),
            candles,
            received_at: timestamp("2025-03-13T00:00:00+03:00"),
        }
    }
}

impl ReadTransport for Fixture {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        self.calls
            .lock()
            .unwrap()
            .push(request.path_and_query.clone());
        let value = if request.path_and_query.contains("/candles.json?") {
            &self.candles
        } else {
            &self.metadata
        };
        Ok(ReadResponse {
            status: 200,
            body: value.to_string(),
            retry_after_seconds: None,
            received_at: self.received_at,
        })
    }
}

fn prepare(fixture: Fixture, dates: &[&str], grace: u32) -> PreparedDaily<Fixture> {
    PreparedDaily::prepare("SBER", dates, grace, clock("2025-03-13T04:00:00Z"), fixture).unwrap()
}

#[test]
fn supplied_schedule_preserves_holes_and_metadata_without_history_reads() {
    let mut fixture = Fixture::new();
    fixture.candles["candles"]["data"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    fixture.candles["candles.cursor"]["data"] = json!([[0, 2, 2]]);
    let calls = fixture.calls.clone();
    let prepared = prepare(fixture, &["2025-03-10", "2025-03-11", "2025-03-12"], 0);
    let request = prepared.request();
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(calls.lock().unwrap()[0]
        .contains("securities.columns=SECID,BOARDID,MINSTEP,LOTSIZE,CURRENCYID,SECTYPE"));
    assert_eq!(request.slots().len(), 3);
    assert_eq!(request.series().shape.adjustment, Adjustment::Raw);
    assert_eq!(
        request
            .series()
            .shape
            .calendar
            .as_ref()
            .unwrap()
            .id
            .as_str(),
        "moex-tqbr-moscow-civil-day"
    );
    let instrument = prepared
        .catalog()
        .instrument(&request.series().shape.instrument)
        .unwrap();
    assert_eq!(instrument.terms.price_step, "0.01".parse().unwrap());
    let snapshot = prepared
        .provider()
        .describe_capabilities(request.series(), request.range().start());
    let capability = snapshot
        .capabilities
        .iter()
        .find(|c| c.operation == Operation::History)
        .unwrap();
    assert_eq!(capability.entitlement, Entitlement::Unknown);
    assert_eq!(capability.storage, Entitlement::Unknown);
    assert_eq!(capability.freshness, Freshness::Historical);

    let page = prepared.provider().get_history(request, None).unwrap();
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(page.candles.len(), 2);
    assert_eq!(prepared.bar(&page.candles[0]).unwrap().close, 3_175_700);
    let backfill = Backfill::restore(
        request.clone(),
        NonZeroUsize::new(4).unwrap(),
        NonZeroUsize::new(10).unwrap(),
        [page],
        0,
    )
    .unwrap();
    assert_eq!(
        backfill.coverage().gaps,
        [(request.slots()[1], GapKind::MissingBar)]
    );
    assert!(!backfill.coverage().complete());
}

#[test]
fn excluded_day_is_not_inferred_and_unexpected_rows_are_rejected() {
    let fixture = Fixture::new();
    let prepared = prepare(fixture, &["2025-03-10", "2025-03-12"], 0);
    assert_eq!(prepared.request().slots().len(), 2);
    assert_eq!(
        prepared.request().slots()[1].start() - prepared.request().slots()[0].start(),
        2 * 86_400
    );
    assert!(matches!(
        prepared.provider().get_history(prepared.request(), None),
        Err(ProviderError::InvalidResponse(_))
    ));
    let mut fixture = Fixture::new();
    fixture.candles["candles"]["data"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    fixture.candles["candles.cursor"]["data"] = json!([[0, 2, 2]]);
    let prepared = prepare(fixture, &["2025-03-10", "2025-03-12"], 0);
    let page = prepared
        .provider()
        .get_history(prepared.request(), None)
        .unwrap();
    let backfill = Backfill::restore(
        prepared.request().clone(),
        NonZeroUsize::new(4).unwrap(),
        NonZeroUsize::new(10).unwrap(),
        [page],
        0,
    )
    .unwrap();
    assert!(backfill.coverage().complete());
    assert!(backfill.coverage().gaps.is_empty());
}

#[test]
fn grace_and_bar_identity_are_enforced() {
    let prepared = prepare(
        Fixture::new(),
        &["2025-03-10", "2025-03-11", "2025-03-12"],
        60,
    );
    let page = prepared
        .provider()
        .get_history(prepared.request(), None)
        .unwrap();
    assert_eq!(
        page.candles.iter().map(|c| c.finality).collect::<Vec<_>>(),
        [Finality::Final, Finality::Final, Finality::Provisional]
    );
    let mut invalid = page.candles[0].clone();
    invalid.provenance.scope.epoch += 1;
    assert!(prepared.bar(&invalid).is_err());
    invalid = page.candles[0].clone();
    invalid.slot = TimeRange::new(invalid.slot.start(), invalid.slot.end() - 1).unwrap();
    assert!(prepared.bar(&invalid).is_err());
    invalid = page.candles[0].clone();
    invalid.values.close = "1.00001".parse().unwrap();
    assert!(matches!(
        prepared.bar(&invalid),
        Err(DailyHistoryError::Amount { field: "close", .. })
    ));
    let backfill = Backfill::restore(
        prepared.request().clone(),
        NonZeroUsize::new(4).unwrap(),
        NonZeroUsize::new(10).unwrap(),
        [page],
        0,
    )
    .unwrap();
    assert_eq!(
        backfill.coverage().gaps,
        [(prepared.request().slots()[2], GapKind::ProvisionalBar)]
    );
    let mut fixture = Fixture::new();
    fixture.received_at += 60;
    let prepared = prepare(fixture, &["2025-03-10", "2025-03-11", "2025-03-12"], 60);
    let page = prepared
        .provider()
        .get_history(prepared.request(), None)
        .unwrap();
    assert_eq!(page.candles[2].finality, Finality::Final);
}

#[test]
fn out_of_order_iss_rows_are_rejected() {
    let mut fixture = Fixture::new();
    fixture.candles["candles"]["data"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    let prepared = prepare(fixture, &["2025-03-10", "2025-03-11", "2025-03-12"], 0);
    assert!(matches!(
        prepared.provider().get_history(prepared.request(), None),
        Err(ProviderError::InvalidResponse(_))
    ));
}

#[test]
fn invalid_schedule_and_clock_fail_before_transport() {
    let now = clock("2025-03-13T04:00:00Z");
    for dates in [
        vec![],
        vec!["2025-03-10", "2025-03-10"],
        vec!["2025-03-12", "2025-03-10"],
        vec!["2025-03-10", "2025-3-11", "2025-03-12"],
        vec!["2023-03-13", "2025-03-12"],
        vec!["2014-10-26"],
        vec!["2025-03-14"],
    ] {
        let fixture = Fixture::new();
        let calls = fixture.calls.clone();
        assert!(
            PreparedDaily::prepare("SBER", &dates, 0, now, fixture).is_err(),
            "{dates:?}"
        );
        assert!(calls.lock().unwrap().is_empty());
    }
    let fixture = Fixture::new();
    let calls = fixture.calls.clone();
    assert!(matches!(
        PreparedDaily::prepare(
            "SBER",
            &["2025-03-10"],
            0,
            UNIX_EPOCH - Duration::from_secs(1),
            fixture
        ),
        Err(DailyHistoryError::SystemClock)
    ));
    assert!(calls.lock().unwrap().is_empty());
    let before_midnight = clock("2025-03-12T20:59:59Z");
    assert!(
        PreparedDaily::prepare("SBER", &["2025-03-12"], 0, before_midnight, Fixture::new()).is_ok()
    );
    assert!(PreparedDaily::prepare(
        "SBER",
        &["2025-03-12"],
        0,
        clock("2025-03-12T21:00:00Z"),
        Fixture::new()
    )
    .is_ok());
}

#[test]
fn metadata_failure_stops_before_history() {
    let mut fixture = Fixture::new();
    fixture.metadata["securities"]["data"][0][5] = json!("3");
    let calls = fixture.calls.clone();
    assert!(PreparedDaily::prepare(
        "SBER",
        &["2025-03-10"],
        0,
        clock("2025-03-13T04:00:00Z"),
        fixture
    )
    .is_err());
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(!calls.lock().unwrap()[0].contains("/candles.json?"));
}
