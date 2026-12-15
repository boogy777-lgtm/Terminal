//! Round 8, AT-12/45/46. Synthetic HTTP/pages, no network or credentials.
//! Windows x64, workspace-pinned Rust 1.100.1.
//! `cargo test --offline --locked -p terminal-data -j 2 --test capabilities`
use terminal_application::{analyze_v2, fixture};
use terminal_data::{coverage::*, identity::*, provider::*, recovery::recovery_ranges};

const DAY: i64 = 86_400;
const START: i64 = 1_704_067_200; // 2024-01-01 in the synthetic UTC calendar.

fn label(value: &str) -> Label {
    Label::new(value).unwrap()
}

fn fixture_history(
    days: i64,
    freshness: Freshness,
    quantity_unit: QuantityUnit,
) -> (HistoryRequest, HistoryProfiles<()>) {
    let provider = label("fixture");
    let endpoint = label("local");
    let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", provider.as_str()).unwrap();
    series.shape.calendar = Some(Versioned {
        id: label("fixture-utc"),
        version: 1,
    });
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = quantity_unit;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.resolution = Resolution::Seconds((DAY as u32).try_into().unwrap());
    let range = TimeRange::new(START, START + days * DAY).unwrap();
    let listing = HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: provider.clone(),
            instrument: series.shape.instrument.clone(),
            symbol: label("SBER"),
            version: 1,
            valid: range,
        },
        shape: series.shape.clone(),
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Granted,
            freshness,
            storage: Entitlement::Unknown,
            available_range: Some(range),
            basis: label("fixture"),
        },
        native: (),
    };
    let connection = Connection {
        id: endpoint.clone(),
        endpoint_profile: endpoint.clone(),
        credential_reference: Some(label("fixture-credential-reference")),
        quota_scope: Some(label("fixture-quota")),
    };
    let profiles = HistoryProfiles::new(
        ProviderDefinition {
            id: provider,
            adapter_version: 1,
            transport_profile: label("fixture"),
            operations: vec![Operation::History],
            settings: vec![],
        },
        connection,
        vec![listing],
    )
    .unwrap();
    let scope = StreamScope {
        connection: endpoint,
        stream: label("daily"),
        epoch: 1,
        mapping_version: 1,
    };
    let slots = (0..days)
        .map(|day| TimeRange::new(START + day * DAY, START + (day + 1) * DAY).unwrap())
        .collect();
    let request = HistoryRequest::new(series, scope, range, slots).unwrap();
    (request, profiles)
}

fn response(
    request: &HistoryRequest,
    status: u16,
    retry_after_seconds: Option<u64>,
) -> ReadResponse {
    ReadResponse {
        status,
        retry_after_seconds,
        received_at: request.range().end() + DAY,
        body: String::new(),
    }
}

// Simulates the decoder boundary after HTTP response classification, not a
// payload decoder for an external provider.
fn history_reply(
    request: &HistoryRequest,
    profiles: &HistoryProfiles<()>,
    response: &ReadResponse,
    cursor: Option<&str>,
    end: PageEnd,
    rows: impl IntoIterator<Item = usize>,
) -> Result<HistoryPage, ProviderError> {
    response.require_success()?;
    let freshness = profiles.listing(request)?.capability.freshness;
    let candles = rows
        .into_iter()
        .map(|row| {
            let slot = request.slots()[row];
            let price = (100 + row).to_string().parse().unwrap();
            Candle {
                slot,
                values: Ohlcv {
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                    volume: "7".parse().unwrap(),
                },
                finality: FinalityPolicy::CalendarElapsed {
                    settlement_grace_seconds: 0,
                }
                .classify(slot, response.received_at, freshness),
                provenance: Provenance {
                    scope: request.scope().clone(),
                    native_id: label(&row.to_string()),
                    native_revision: None,
                    observed_at: response.received_at,
                    source_time: Some(slot.start()),
                    source_end: None,
                    freshness,
                },
            }
        })
        .collect();
    Ok(HistoryPage {
        series: request.series().clone(),
        scope: request.scope().clone(),
        requested: request.range(),
        cursor: cursor.map(label),
        end,
        candles,
    })
}

fn describe(profiles: &HistoryProfiles<()>, series: &SeriesId) -> CapabilitySnapshot {
    profiles.describe(series, START, |listing, _| {
        listing.capability.available_range
    })
}

fn history_input(request: &HistoryRequest) -> InputRequirement {
    InputRequirement {
        shape: request.series().shape.clone(),
        operation: Operation::History,
        history: Some(request.range()),
        warmup_bars: 0,
        required: true,
        require_realtime: false,
    }
}

fn restore(
    request: &HistoryRequest,
    pages: impl IntoIterator<Item = HistoryPage>,
    applied: usize,
) -> Result<Backfill, CoverageError> {
    Backfill::restore(
        request.clone(),
        3.try_into().unwrap(),
        request.slots().len().try_into().unwrap(),
        pages,
        applied,
    )
}

#[test]
fn missing_oi_and_book_have_reasons_while_ema_replays_tick_volume_bars() {
    let (request, profiles) = fixture_history(51, Freshness::Historical, QuantityUnit::TickVolume);
    let page = history_reply(
        &request,
        &profiles,
        &response(&request, 200, None),
        None,
        PageEnd::End(Terminator::UnpaginatedResponse),
        0..51,
    )
    .unwrap();
    let job = restore(&request, [page], 1).unwrap();
    let coverage = job.coverage();
    assert!(coverage.complete());
    let mut ema = history_input(&request);
    ema.warmup_bars = 50;
    let caps = describe(&profiles, request.series());
    assert_eq!(
        ema.assess(&caps, coverage.verified_slots.len(), false),
        InputStatus::Ready
    );
    for channel in [Channel::OpenInterest, Channel::OrderBook] {
        let mut optional = request.series().clone();
        optional.shape.channel = channel;
        let input = InputRequirement {
            shape: optional.shape.clone(),
            operation: Operation::Snapshot,
            history: None,
            warmup_bars: 0,
            required: false,
            require_realtime: false,
        };
        assert_eq!(
            input.assess(&describe(&profiles, &optional), 0, false),
            InputStatus::Unsupported,
            "{channel:?}"
        );
    }

    assert_eq!(
        coverage.series.shape.quantity_unit,
        QuantityUnit::TickVolume
    );
    let exchange_volume = InputRequirement {
        shape: SeriesShape {
            quantity_unit: QuantityUnit::Shares,
            ..ema.shape
        },
        ..ema
    };
    assert_eq!(
        exchange_volume.assess(&caps, 51, false),
        InputStatus::Unsupported
    );
    let mut bars = fixture::daily(1, 51); // The fixture supplies dates only.
    for (bar, candle) in bars.iter_mut().zip(job.candles()) {
        assert_eq!(candle.values.close.scale(), 0);
        assert_eq!(candle.values.volume.scale(), 0);
        let close = i64::try_from(candle.values.close.coefficient()).unwrap() * 10_000;
        bar.bar.open = close;
        bar.bar.high = close;
        bar.bar.low = close;
        bar.bar.close = close;
        bar.bar.volume = i64::try_from(candle.values.volume.coefficient()).unwrap();
    }
    let replay = analyze_v2("d1", &bars, &[21, 50]).unwrap().pop().unwrap();
    assert_eq!(replay.points[19].ema, [None, None]);
    assert_eq!(replay.points[20].ema, [Some(1_100_000.0), None]);
    assert_eq!(
        replay.points[50].ema,
        [Some(1_400_000.0), Some(1_255_000.0)]
    );
    assert_eq!(replay.points[50].bar.bar.volume, 7);
}

#[test]
fn quota_and_unavailability_preserve_expired_access_until_delayed_success() {
    let delayed = Freshness::Delayed { seconds: 900 };
    let (request, profiles) = fixture_history(1, delayed, QuantityUnit::Shares);
    let mut input = history_input(&request);
    let end = PageEnd::End(Terminator::UnpaginatedResponse);
    for (status, retry, error, health) in [
        (401, None, ProviderError::AuthRequired, Health::AuthRequired),
        (
            429,
            Some(37),
            ProviderError::Quota {
                retry_after_seconds: Some(37),
            },
            Health::RateLimited {
                retry_after_seconds: Some(37),
            },
        ),
        (
            429,
            None,
            ProviderError::Quota {
                retry_after_seconds: None,
            },
            Health::RateLimited {
                retry_after_seconds: None,
            },
        ),
        (503, None, ProviderError::Unavailable, Health::Unavailable),
    ] {
        let reply = history_reply(
            &request,
            &profiles,
            &response(&request, status, retry),
            None,
            end.clone(),
            [0],
        );
        assert_eq!(reply, Err(error), "HTTP {status}");
        profiles.observe(request.series(), &reply);
        assert_eq!(profiles.health(), health, "HTTP {status}");
        assert_eq!(
            input.assess(&describe(&profiles, request.series()), 0, false),
            InputStatus::AuthRequired,
            "HTTP {status} cannot renew an expired credential"
        );
    }

    let ok = history_reply(
        &request,
        &profiles,
        &response(&request, 200, None),
        None,
        end.clone(),
        [0],
    );
    assert_eq!(
        ok.as_ref().unwrap().candles[0].provenance.freshness,
        delayed
    );
    profiles.observe(request.series(), &ok);
    let caps = describe(&profiles, request.series());
    assert_eq!(profiles.health(), Health::Available);
    assert_eq!(caps.capabilities[0].freshness, delayed);
    assert_eq!(caps.capabilities[0].storage, Entitlement::Unknown);
    assert_eq!(input.assess(&caps, 1, false), InputStatus::Ready);
    input.require_realtime = true;
    assert_eq!(input.assess(&caps, 1, false), InputStatus::DelayNotAllowed);

    let denied = history_reply(
        &request,
        &profiles,
        &response(&request, 403, None),
        None,
        end,
        [0],
    );
    assert_eq!(denied, Err(ProviderError::NotEntitled));
    profiles.observe(request.series(), &denied);
    assert_eq!(profiles.health(), Health::NotEntitled);
    assert_eq!(
        input.assess(&describe(&profiles, request.series()), 0, false),
        InputStatus::NotEntitled
    );
}

#[test]
fn successful_terminal_page_does_not_cover_a_missing_page() {
    let (request, profiles) = fixture_history(4, Freshness::Historical, QuantityUnit::Shares);
    let ok = response(&request, 200, None);
    let first = history_reply(
        &request,
        &profiles,
        &ok,
        None,
        PageEnd::Next(label("page-2")),
        [0],
    )
    .unwrap();
    let interrupted = restore(&request, [first.clone()], 0).unwrap();
    assert_eq!(interrupted.next_cursor(), Some(&label("page-2")));
    assert!(!interrupted.coverage().complete());

    let end = PageEnd::End(Terminator::VerifiedCursor);
    let skipped = history_reply(
        &request,
        &profiles,
        &ok,
        Some("page-3"),
        end.clone(),
        [2, 3],
    )
    .unwrap();
    assert_eq!(
        restore(&request, [first.clone(), skipped], 0),
        Err(CoverageError::WrongCursor)
    );
    let partial = history_reply(&request, &profiles, &ok, Some("page-2"), end, [2, 3]);
    profiles.observe(request.series(), &partial);
    assert_eq!(profiles.health(), Health::Available);
    let partial = partial.unwrap();
    let job = restore(&request, [first.clone(), partial.clone()], 0).unwrap();
    let coverage = job.coverage();
    let slots = request.slots();
    assert_eq!(coverage.pagination, Some(Terminator::VerifiedCursor));
    assert_eq!(coverage.verified_slots, [slots[0], slots[2], slots[3]]);
    assert_eq!(coverage.gaps, [(slots[1], GapKind::MissingBar)]);
    assert!(!coverage.complete());
    assert_eq!(
        recovery_ranges(&request, &[coverage], None, None),
        [slots[1]]
    );
    assert_eq!(
        restore(&request, [first, partial], 2),
        Err(CoverageError::InvalidAppliedCursor)
    );
}
