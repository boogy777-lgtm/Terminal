//! HEX-01 / MOX-02: actual ISS adapter -> existing port -> backfill -> domain.
//! Offline fixture; run `cargo test --offline --locked -j2 -p terminal-provider-moex --test protocol_swap`.
use chrono::{DateTime, FixedOffset};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    num::{NonZeroU32, NonZeroU64},
    sync::{Arc, Mutex},
};
use terminal_application::journal::{HistoryRange, HistoryView, JournalError, RecoveryJournal};
use terminal_data::{
    coverage::{Backfill, BackfillStore, CommitError, CoverageError, HistoryRequest},
    identity::*,
    journal::{Acceptance, CandlePartition},
    provider::*,
};
use terminal_domain::{validate_daily_bars, Bar};
use terminal_provider_moex::{IssListing, Moex};
use terminal_storage::SqliteJournal;

const CAPTURE: &str = include_str!("fixtures/sber-tqbr-daily.json");

fn label(s: &str) -> Label {
    Label::new(s).unwrap()
}
fn range(start: i64, end: i64) -> TimeRange {
    TimeRange::new(start, end).unwrap()
}
fn start() -> i64 {
    DateTime::parse_from_rfc3339("2025-03-10T00:00:00+03:00")
        .unwrap()
        .timestamp()
}
fn window() -> TimeRange {
    range(start(), start() + 3 * 86_400)
}
fn series() -> SeriesId {
    let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", "moex.iss").unwrap();
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: label("equity-moscow"),
        version: 1,
    });
    series
}
fn scope() -> StreamScope {
    StreamScope {
        connection: label("free"),
        stream: label("candles"),
        epoch: 7,
        mapping_version: 3,
    }
}
fn request(series: SeriesId, scope: StreamScope) -> HistoryRequest {
    HistoryRequest::new(
        series,
        scope,
        window(),
        (0..3)
            .map(|day| range(start() + day * 86_400, start() + (day + 1) * 86_400))
            .collect(),
    )
    .unwrap()
}

#[derive(Clone, Default)]
struct Script {
    responses: Arc<Mutex<VecDeque<(usize, ReadResponse)>>>,
    requests: Arc<Mutex<Vec<String>>>,
}
impl Script {
    fn new(responses: Vec<(usize, u16, Value)>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(
                responses
                    .into_iter()
                    .map(|(offset, status, body)| {
                        (
                            offset,
                            ReadResponse {
                                status,
                                body: body.to_string(),
                                received_at: window().end() + 600,
                                retry_after_seconds: None,
                            },
                        )
                    })
                    .collect(),
            )),
            requests: Arc::default(),
        }
    }
}
impl ReadTransport for Script {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        self.requests
            .lock()
            .unwrap()
            .push(request.path_and_query.clone());
        let (offset, response) = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected transport request");
        assert!(
            request
                .path_and_query
                .contains(&format!("&start={offset}&")),
            "{}",
            request.path_and_query
        );
        assert!(request
            .path_and_query
            .contains("/boards/TQBR/securities/SBER/"));
        Ok(response)
    }
}

fn adapter(script: Script, finality: FinalityPolicy) -> Moex<Script> {
    Moex::new(
        Connection {
            id: label("free"),
            endpoint_profile: label("public"),
            credential_reference: None,
            quota_scope: None,
        },
        vec![HistoryListing {
            mapping: ProviderSymbolMapping {
                provider: label("moex.iss"),
                instrument: series().shape.instrument.clone(),
                symbol: label("SBER"),
                version: 3,
                valid: window(),
            },
            shape: series().shape,
            capability: Capability {
                operation: Operation::History,
                entitlement: Entitlement::Granted,
                freshness: Freshness::Historical,
                storage: Entitlement::Granted,
                available_range: Some(window()),
                basis: label("fixture"),
            },
            native: IssListing {
                engine: label("stock"),
                market: label("shares"),
                candle_interval: 24,
                market_offset: FixedOffset::east_opt(10_800).unwrap(),
            },
        }],
        script,
        finality,
    )
    .unwrap()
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

/// Fixture-only exact conversion into the existing daily domain contract.
fn units(value: Decimal, scale: u8) -> i64 {
    let coefficient = value.coefficient();
    let n = if value.scale() <= scale {
        coefficient
            .checked_mul(10_i128.pow(u32::from(scale - value.scale())))
            .unwrap()
    } else {
        let divisor = 10_i128.pow(u32::from(value.scale() - scale));
        assert_eq!(
            coefficient % divisor,
            0,
            "fixture must be exactly representable"
        );
        coefficient / divisor
    };
    i64::try_from(n).unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct DomainResult {
    series: SeriesId,
    bars: Vec<Bar>,
    provenance: Vec<Provenance>,
}

/// One consumer operates solely on the existing provider port, regardless of
/// how ISS columns and pagination are represented by the real adapter.
fn consume(port: &dyn MarketDataProvider) -> (DomainResult, Terminator) {
    let request = request(series(), scope());
    let mut state = Backfill::new(
        request.clone(),
        4.try_into().unwrap(),
        10.try_into().unwrap(),
    );
    let mut store = Memory(state.clone());
    loop {
        let page = port.get_history(&request, state.next_cursor()).unwrap();
        state.ingest(&mut store, page).unwrap();
        if state.ended() {
            break;
        }
        assert_eq!(
            state.apply(&mut store),
            Err(CommitError::Evidence(CoverageError::InvalidAppliedCursor))
        );
    }
    let coverage = state.coverage();
    assert!(coverage.complete());
    state.apply(&mut store).unwrap();
    let bars = state
        .candles()
        .map(|candle| Bar {
            date: DateTime::from_timestamp(candle.slot.start(), 0)
                .unwrap()
                .with_timezone(&FixedOffset::east_opt(10_800).unwrap())
                .format("%Y-%m-%d")
                .to_string(),
            open: units(candle.values.open, 4),
            high: units(candle.values.high, 4),
            low: units(candle.values.low, 4),
            close: units(candle.values.close, 4),
            volume: units(candle.values.volume, 0),
        })
        .collect::<Vec<_>>();
    validate_daily_bars(&bars).unwrap();
    (
        DomainResult {
            series: request.series().clone(),
            bars,
            provenance: state.candles().map(|c| c.provenance.clone()).collect(),
        },
        coverage.pagination.unwrap(),
    )
}

fn cursor_page(first: usize, count: usize) -> Value {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let original_columns = capture["candles"]["columns"].as_array().unwrap();
    let original_rows = capture["candles"]["data"].as_array().unwrap();
    // Drop optional value, change case/order, and add an ignored nullable field.
    let order = [6, 5, 1, 0, 7, 3, 2];
    let mut columns = order
        .iter()
        .map(|&i| Value::String(original_columns[i].as_str().unwrap().to_uppercase()))
        .collect::<Vec<_>>();
    columns.push(json!("extra_optional"));
    let data: Vec<_> = original_rows[first..first + count]
        .iter()
        .map(|row| {
            let values = row.as_array().unwrap();
            let mut reordered = order.iter().map(|&i| values[i].clone()).collect::<Vec<_>>();
            reordered.push(Value::Null);
            Value::Array(reordered)
        })
        .collect();
    json!({ "metadata": {"irrelevant": true},
        "candles": { "columns": columns, "data": data },
        "candles.cursor": { "columns": ["PAGESIZE", "TOTAL", "INDEX"], "data": [[2, 3, first]] } })
}

#[test]
fn protocol_variants_reach_same_port_consumer_and_domain_with_complete_coverage() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut empty = capture.clone();
    empty["candles"]["data"] = json!([]);
    let original = Script::new(vec![(0, 200, capture), (3, 200, empty)]);
    let revised = Script::new(vec![
        (0, 200, cursor_page(0, 2)),
        (2, 200, cursor_page(2, 1)),
    ]);
    let policy = FinalityPolicy::CalendarElapsed {
        settlement_grace_seconds: 0,
    };
    let (a, a_end) = consume(&adapter(original.clone(), policy));
    let (b, b_end) = consume(&adapter(revised.clone(), policy));
    assert_eq!(a_end, Terminator::EmptyOffsetProbe);
    assert_eq!(b_end, Terminator::VerifiedCursor);
    assert_eq!(a, b);
    assert_eq!(a.bars.len(), 3);
    assert_eq!(a.bars[0].close, 3_175_700);
    assert_eq!(a.bars[2].volume, 41_964_450);
    assert_eq!(a.provenance[0].scope, scope());
    assert_eq!(original.requests.lock().unwrap().len(), 2);
    assert_eq!(revised.requests.lock().unwrap().len(), 2);
}

#[test]
fn protocol_missing_required_fields_bad_cursor_and_malformed_envelopes_are_refused() {
    let good: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut no_volume = good.clone();
    no_volume["candles"]["columns"]
        .as_array_mut()
        .unwrap()
        .remove(5);
    for row in no_volume["candles"]["data"].as_array_mut().unwrap() {
        row.as_array_mut().unwrap().remove(5);
    }
    let mut duplicated = good.clone();
    duplicated["candles"]["columns"][0] = json!("CLOSE");
    let mut short_row = good.clone();
    short_row["candles"]["data"][0]
        .as_array_mut()
        .unwrap()
        .pop();
    let mut bad_cursor = cursor_page(0, 2);
    bad_cursor["candles.cursor"]["data"][0][2] = json!(1);
    for body in [
        no_volume,
        duplicated,
        short_row,
        bad_cursor,
        json!({"data": good["candles"]}),
    ] {
        let script = Script::new(vec![(0, 200, body)]);
        let result = adapter(script, FinalityPolicy::Unconfirmed)
            .get_history(&request(series(), scope()), None);
        assert!(
            matches!(result, Err(ProviderError::InvalidResponse(_))),
            "{result:?}"
        );
    }
}

#[test]
fn protocol_port_refuses_wrong_identity_before_any_transport() {
    let script = Script::default();
    let adapter = adapter(script.clone(), FinalityPolicy::Unconfirmed);
    let mut wrong_board = series();
    wrong_board.shape.instrument.board = label("OTHER");
    let mut wrong_source = series();
    wrong_source.source = SeriesSource::Provider(label("other-provider"));
    let mut wrong_version = scope();
    wrong_version.mapping_version += 1;
    let mut wrong_connection = scope();
    wrong_connection.connection = label("other-connection");
    for req in [
        request(wrong_board, scope()),
        request(wrong_source, scope()),
        request(series(), wrong_version),
        request(series(), wrong_connection),
    ] {
        assert!(adapter.get_history(&req, None).is_err());
    }
    assert!(script.requests.lock().unwrap().is_empty());
}

#[test]
fn protocol_consumer_rejects_tampered_series_scope_and_candle_provenance() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let api = adapter(
        Script::new(vec![(0, 200, capture)]),
        FinalityPolicy::Unconfirmed,
    );
    let request = request(series(), scope());
    let page = api.get_history(&request, None).unwrap();
    let mut consumer = Backfill::new(request, 3.try_into().unwrap(), 10.try_into().unwrap());
    let mut store = Memory(consumer.clone());
    let initial = consumer.clone();

    let mut wrong_board = page.clone();
    wrong_board.series.shape.instrument.board = label("OTHER");
    let mut wrong_version = page.clone();
    wrong_version.scope.mapping_version += 1;
    for wrong in [wrong_board, wrong_version] {
        assert_eq!(
            consumer.ingest(&mut store, wrong),
            Err(CommitError::Evidence(CoverageError::WrongPage))
        );
        assert_eq!(consumer, initial);
        assert_eq!(store.0, initial);
    }

    let mut wrong_candle = page.clone();
    wrong_candle.candles[0].provenance.scope.epoch += 1;
    assert_eq!(
        consumer.ingest(&mut store, wrong_candle),
        Err(CommitError::Evidence(CoverageError::UnexpectedCandle))
    );
    assert_eq!(consumer, initial);
    assert_eq!(store.0, initial);
    assert!(consumer.ingest(&mut store, page).unwrap());
}

#[test]
fn protocol_finality_and_http_failures_remain_distinct_from_empty_history() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let mut empty = capture.clone();
    empty["candles"]["data"] = json!([]);
    let api = adapter(
        Script::new(vec![
            (0, 200, capture),
            (0, 200, empty),
            (0, 403, json!({})),
            (0, 404, json!({})),
        ]),
        FinalityPolicy::Unconfirmed,
    );
    let request = request(series(), scope());
    let page = api.get_history(&request, None).unwrap();
    assert!(page
        .candles
        .iter()
        .all(|c| c.finality == Finality::Provisional));
    let empty = api.get_history(&request, None).unwrap();
    assert!(empty.candles.is_empty());
    assert_eq!(empty.end, PageEnd::End(Terminator::EmptyOffsetProbe));
    let state = Backfill::restore(
        request.clone(),
        1.try_into().unwrap(),
        1.try_into().unwrap(),
        [empty],
        0,
    )
    .unwrap();
    assert!(!state.coverage().complete());
    assert_eq!(state.coverage().gaps.len(), 3);
    assert_eq!(
        api.get_history(&request, None),
        Err(ProviderError::NotEntitled)
    );
    assert_eq!(
        api.get_history(&request, None),
        Err(ProviderError::NotFound)
    );
}

#[test]
fn captured_candles_survive_partitioned_sqlite_history_and_reject_tampering() {
    let capture: Value = serde_json::from_str(CAPTURE).unwrap();
    let api = adapter(
        Script::new(vec![(0, 200, capture.clone()), (0, 200, capture)]),
        FinalityPolicy::Unconfirmed,
    );
    let req = request(series(), scope());
    let mut next_scope = scope();
    next_scope.epoch += 1;
    let next_req = request(series(), next_scope);
    let page = api.get_history(&req, None).unwrap();
    let next_page = api.get_history(&next_req, None).unwrap();
    let namespace = label("tenant/α");
    let version = NonZeroU32::new(1).unwrap();
    let partition = CandlePartition::new(&req, &namespace, version).unwrap();
    let next_partition = CandlePartition::new(&next_req, &namespace, version).unwrap();
    assert_ne!(partition.key(), next_partition.key());
    let mut unknown = page.candles[0].clone();
    unknown.provenance.native_revision = Some(u64::MAX);
    unknown.provenance.freshness = Freshness::Unknown;
    let mut initial = page.candles[1].clone();
    initial.provenance.freshness = Freshness::Delayed { seconds: 900 };
    let mut corrected = initial.clone();
    corrected.values.close = corrected.values.open;
    corrected.finality = Finality::Final;
    let received = initial.provenance.observed_at;
    let stamp = |sequence, revision, available_at, source_sequence| Acceptance {
        sequence: NonZeroU64::new(sequence).unwrap(),
        source_sequence,
        revision,
        available_at,
    };
    let inputs = [
        (unknown, stamp(1, 0, None, Some(u64::MAX))),
        (initial, stamp(2, 0, Some(received + 100), None)),
        (corrected, stamp(3, 1, Some(received + 900), Some(123))),
    ];
    let entries: Vec<_> = inputs
        .iter()
        .map(|(c, s)| partition.encode(&page.series, c, *s).unwrap())
        .collect();
    let other = next_partition
        .encode(
            &next_page.series,
            &next_page.candles[0],
            stamp(1, 0, None, None),
        )
        .unwrap();
    assert!(partition.decode(&other).is_err());
    assert!(next_partition.decode(&entries[0]).is_err());
    assert!(partition
        .encode(
            &next_page.series,
            &next_page.candles[0],
            stamp(4, 0, None, None)
        )
        .is_err());
    let mut wrong_slot = page.candles[0].clone();
    wrong_slot.slot = range(start(), start() + 1);
    assert!(partition
        .encode(&page.series, &wrong_slot, stamp(4, 0, None, None))
        .is_err());
    let different = request(
        {
            let mut s = series();
            s.shape.instrument.code = label("OTHER");
            s
        },
        scope(),
    );
    let different_partition = CandlePartition::new(&different, &namespace, version).unwrap();
    assert_ne!(partition.key(), different_partition.key());
    assert!(different_partition.decode(&entries[0]).is_err());
    assert!(partition
        .encode(
            different.series(),
            &page.candles[0],
            stamp(4, 0, None, None)
        )
        .is_err());
    let different_version =
        CandlePartition::new(&req, &namespace, NonZeroU32::new(2).unwrap()).unwrap();
    assert!(different_version.decode(&entries[0]).is_err());
    assert_ne!(
        partition.key(),
        CandlePartition::new(&req, &label("tenant/α:1"), version)
            .unwrap()
            .key()
    );
    let mut connection = scope();
    connection.connection = label("free:7");
    let mut stream = scope();
    stream.stream = label("candles:7");
    let mut mapping = scope();
    mapping.mapping_version += 1;
    for changed_scope in [connection, stream, mapping] {
        let changed_request = request(series(), changed_scope);
        let changed_partition =
            CandlePartition::new(&changed_request, &namespace, version).unwrap();
        assert_ne!(partition.key(), changed_partition.key());
        assert!(changed_partition.decode(&entries[0]).is_err());
    }
    let mut exact = page.candles[0].clone();
    let tiny: Decimal = "0.00000000000000000000000000000000000001".parse().unwrap();
    exact.values = Ohlcv {
        open: tiny,
        high: tiny,
        low: tiny,
        close: tiny,
        volume: "170141183460469231731687303715884105727".parse().unwrap(),
    };
    let exact_stamp = stamp(4, u32::MAX, None, Some(u64::MAX));
    let exact_entry = partition.encode(&page.series, &exact, exact_stamp).unwrap();
    assert_eq!(
        partition.decode(&exact_entry).unwrap(),
        (exact, exact_stamp)
    );
    assert!(partition
        .encode(
            &page.series,
            &page.candles[0],
            stamp(4, 0, Some(received - 1), None)
        )
        .is_err());
    let mut changed = entries[0].clone();
    changed.metadata.as_mut().unwrap().available_at = Some(received);
    assert!(partition.decode(&changed).is_err());
    for edit in ["schema", "partition", "slot_end", "extra"] {
        let mut bad = entries[0].clone();
        let mut body: Value = serde_json::from_slice(&bad.record.payload).unwrap();
        match edit {
            "schema" => body["schema"] = json!(2),
            "partition" => body["partition"] = json!("foreign"),
            "slot_end" => body["slot_end"] = json!(start() + 1),
            _ => body["extra"] = json!(true),
        }
        bad.record.payload = serde_json::to_vec(&body).unwrap();
        assert!(partition.decode(&bad).is_err(), "{edit}");
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.sqlite");
    {
        let db = SqliteJournal::open(&path).unwrap();
        db.append_events(partition.key(), &entries).unwrap();
        db.append_events(next_partition.key(), std::slice::from_ref(&other))
            .unwrap();
        let mut conflict = entries[0].clone();
        conflict.record.payload.push(b' ');
        assert!(matches!(
            db.append_events(partition.key(), &[conflict]),
            Err(JournalError::Conflict(_))
        ));
    }
    {
        let db = SqliteJournal::open(&path).unwrap();
        let history = |view| {
            let mut rows = Vec::new();
            db.history_into(
                partition.key(),
                HistoryRange {
                    from: window().start(),
                    to: window().end(),
                    after: None,
                    ingested_through: None,
                    view,
                },
                10,
                &mut rows,
            )
            .unwrap();
            rows
        };
        let all = history(HistoryView::AllRevisions);
        assert_eq!(all, entries);
        for (row, expected) in all.iter().zip(&inputs) {
            assert_eq!(partition.decode(row).unwrap(), *expected);
        }
        assert!(history(HistoryView::KnownAt(received + 99)).is_empty());
        assert_eq!(
            history(HistoryView::KnownAt(received + 100)),
            vec![entries[1].clone()]
        );
        assert_eq!(
            history(HistoryView::KnownAt(received + 900)),
            vec![entries[2].clone()]
        );
        assert_eq!(
            history(HistoryView::Corrected),
            vec![entries[0].clone(), entries[2].clone()]
        );
        let mut rows = Vec::new();
        db.history_into(
            next_partition.key(),
            HistoryRange {
                from: window().start(),
                to: window().end(),
                after: None,
                ingested_through: None,
                view: HistoryView::AllRevisions,
            },
            10,
            &mut rows,
        )
        .unwrap();
        assert_eq!(rows, vec![other]);
    }
    dir.close().unwrap();
}
