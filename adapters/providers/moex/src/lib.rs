//! MOEX ISS candles and FUTOI participant positions use a scoped public HTTPS transport.
use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone as _, Utc};
use serde_json::Value;
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};

mod catalog;
mod daily;
pub mod futoi;
pub mod futoi_history;
mod listing;
mod public_iss;

pub use daily::{
    daily_tqbr, daily_tqbr_series, prepare_daily_tqbr, DailyHistory, DailyHistoryError,
    PreparedDaily,
};
pub use public_iss::PublicIss;

#[derive(Debug, Clone)]
pub struct IssListing {
    pub engine: Label,
    pub market: Label,
    /// Validated against ISS durations/candleborders for this listing by the host.
    pub candle_interval: u32,
    pub market_offset: FixedOffset,
}

pub struct Moex<T> {
    profiles: HistoryProfiles<IssListing>,
    listings: listing::Listings,
    transport: T,
    finality: FinalityPolicy,
    catalog: Option<terminal_data::identity::catalog::Catalog>,
}

fn label(s: &str) -> Label {
    Label::new(s).expect("constant label")
}
fn malformed(reason: &str) -> ProviderError {
    ProviderError::InvalidResponse(reason.into())
}

fn iss_decimal(value: &Value) -> Result<Decimal, ProviderError> {
    value
        .as_number()
        .ok_or_else(|| malformed("missing ISS numeric field"))?
        .as_str()
        .parse()
        .map_err(|_| malformed("invalid exact ISS decimal"))
}

impl<T: ReadTransport> Moex<T> {
    /// Catalog-bound adapter. Listings and all subsequent requests must agree
    /// with the immutable catalog snapshot; no native volume conversion occurs.
    pub fn new_with_catalog(
        connection: Connection,
        listings: Vec<HistoryListing<IssListing>>,
        transport: T,
        finality: FinalityPolicy,
        catalog: terminal_data::identity::catalog::Catalog,
    ) -> Result<Self, ProviderError> {
        catalog::check_addresses(&listings)?;
        for listing in &listings {
            let request = HistoryRequest::new(
                SeriesId {
                    shape: listing.shape.clone(),
                    source: SeriesSource::Provider(listing.mapping.provider.clone()),
                },
                StreamScope {
                    connection: connection.id.clone(),
                    stream: label("catalog-validation"),
                    epoch: 0,
                    mapping_version: listing.mapping.version,
                },
                listing.mapping.valid,
                vec![],
            )
            .map_err(|error| ProviderError::InvalidRequest(format!("catalog: {error:?}")))?;
            catalog::admit(&catalog, &request, listing)?;
        }
        let mut provider = Self::new(connection, listings, transport, finality)?;
        provider.catalog = Some(catalog);
        Ok(provider)
    }

    /// Legacy configuration path. Call `new_with_catalog` when catalog
    /// guarantees are required; this constructor cannot infer contract terms.
    pub fn new(
        connection: Connection,
        listings: Vec<HistoryListing<IssListing>>,
        transport: T,
        finality: FinalityPolicy,
    ) -> Result<Self, ProviderError> {
        if listings.iter().any(|l| {
            l.native.candle_interval == 0
                || [
                    &l.native.engine,
                    &l.native.market,
                    &l.mapping.instrument.board,
                    &l.mapping.symbol,
                ]
                .into_iter()
                .any(|segment| {
                    matches!(segment.as_str(), "." | "..")
                        || segment.as_str().chars().any(|c| matches!(c, '/' | '\\'))
                })
        }) {
            return Err(ProviderError::InvalidRequest(
                "invalid ISS candle interval or listing address".into(),
            ));
        }
        let listing_index = listing::Listings::new(&listings);
        let profiles = HistoryProfiles::new(
            ProviderDefinition {
                id: label("moex.iss"),
                adapter_version: 1,
                transport_profile: label("iss-v1-https-json-candles"),
                operations: vec![Operation::Resolve, Operation::History],
                settings: vec![Setting {
                    key: label("endpoint_profile"),
                    required: true,
                    kind: SettingKind::Profile,
                }],
            },
            connection,
            listings,
        )?;
        Ok(Self {
            profiles,
            listings: listing_index,
            transport,
            finality,
            catalog: None,
        })
    }

    fn history(
        &self,
        request: &HistoryRequest,
        cursor: Option<&Label>,
    ) -> Result<DecodedHistory, ProviderError> {
        let listing = self.profiles.listing(request)?;
        self.listings.check_history(request)?;
        if let Some(catalog) = &self.catalog {
            catalog::admit(catalog, request, listing)?;
        }
        let start = match cursor {
            None => 0,
            Some(cursor) => {
                let offset = cursor
                    .as_str()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| ProviderError::InvalidRequest("invalid ISS cursor".into()))?;
                if offset.to_string() != cursor.as_str() {
                    return Err(ProviderError::InvalidRequest(
                        "noncanonical ISS cursor".into(),
                    ));
                }
                offset
            }
        };
        let date = |unix| {
            DateTime::<Utc>::from_timestamp(unix, 0)
                .map(|t| {
                    t.with_timezone(&listing.native.market_offset)
                        .format("%Y-%m-%d")
                        .to_string()
                })
                .ok_or_else(|| ProviderError::InvalidRequest("ISS date out of range".into()))
        };
        let [engine, market, board, symbol] = [
            &listing.native.engine,
            &listing.native.market,
            &listing.mapping.instrument.board,
            &listing.mapping.symbol,
        ]
        .map(|v| url_component(v.as_str()));
        let from = date(request.range().start())?;
        let till = date(request.range().end() - 1)?;
        let interval = listing.native.candle_interval;
        let response = self.transport.get(&ReadRequest {
            path_and_query: format!("/iss/engines/{engine}/markets/{market}/boards/{board}/securities/{symbol}/candles.json?from={from}&till={till}&interval={interval}&start={start}&iss.meta=off"),
            connection: self.profiles.connection.clone(),
        })?;
        response.require_success()?;
        decode(&response, request, listing, cursor, start, self.finality)
    }
}

impl<T: ReadTransport> MarketDataProvider for Moex<T> {
    fn definition(&self) -> &ProviderDefinition {
        &self.profiles.definition
    }
    fn connection(&self) -> &Connection {
        &self.profiles.connection
    }
    fn describe_capabilities(&self, series: &SeriesId, at: i64) -> CapabilitySnapshot {
        self.profiles.describe(series, at, |listing, _| {
            self.listings.capability_range(listing)
        })
    }
    fn resolve_instrument(
        &self,
        symbol: &Label,
        at: i64,
    ) -> Result<ProviderSymbolMapping, ProviderError> {
        self.listings.resolve(symbol, at)
    }
    fn get_history(
        &self,
        request: &HistoryRequest,
        cursor: Option<&Label>,
    ) -> Result<HistoryPage, ProviderError> {
        let result = self.history(request, cursor).map(|decoded| decoded.page);
        self.profiles.observe(request.series(), &result);
        result
    }
    fn health(&self) -> Health {
        self.profiles.health()
    }
}

struct DecodedHistory {
    page: HistoryPage,
    received_at: i64,
    raw_rows: usize,
    cursor_total: Option<usize>,
}

struct Table<'a> {
    columns: &'a [Value],
    rows: &'a [Value],
}

impl<'a> Table<'a> {
    fn read(value: &'a Value) -> Result<Self, ProviderError> {
        let columns = value["columns"]
            .as_array()
            .ok_or_else(|| malformed("ISS columns missing"))?;
        let rows = value["data"]
            .as_array()
            .ok_or_else(|| malformed("ISS data missing"))?;
        let mut names = std::collections::BTreeSet::new();
        if !columns.iter().all(|v| {
            v.as_str()
                .is_some_and(|s| names.insert(s.to_ascii_lowercase()))
        }) || !rows
            .iter()
            .all(|r| r.as_array().is_some_and(|r| r.len() == columns.len()))
        {
            return Err(malformed("invalid ISS table dimensions or columns"));
        }
        Ok(Self { columns, rows })
    }
    fn column(&self, name: &str) -> Result<usize, ProviderError> {
        self.columns
            .iter()
            .position(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
            .ok_or_else(|| malformed(&format!("ISS missing {name} column")))
    }
}

fn decode(
    response: &ReadResponse,
    request: &HistoryRequest,
    listing: &HistoryListing<IssListing>,
    cursor: Option<&Label>,
    start: usize,
    policy: FinalityPolicy,
) -> Result<DecodedHistory, ProviderError> {
    let body: Value =
        serde_json::from_str(&response.body).map_err(|_| malformed("invalid ISS JSON"))?;
    let table = Table::read(&body["candles"])?;
    let count = table.rows.len();
    let next = start
        .checked_add(count)
        .ok_or_else(|| malformed("ISS offset overflow"))?;
    let (end, cursor_total) = if let Some(value) = body.get("candles.cursor") {
        let cursor = Table::read(value)?;
        let [row] = cursor.rows else {
            return Err(malformed("ISS cursor requires one row"));
        };
        let number = |name| -> Result<usize, ProviderError> {
            row[cursor.column(name)?]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| malformed("invalid ISS cursor number"))
        };
        let (index, total, page_size) = (number("INDEX")?, number("TOTAL")?, number("PAGESIZE")?);
        if index != start
            || index > total
            || page_size == 0
            || count != page_size.min(total - index)
        {
            return Err(malformed("incomplete or inconsistent ISS cursor page"));
        }
        let end = if next == total {
            PageEnd::End(Terminator::VerifiedCursor)
        } else {
            PageEnd::Next(label(&next.to_string()))
        };
        (end, Some(total))
    } else if count == 0 {
        (PageEnd::End(Terminator::EmptyOffsetProbe), None)
    } else {
        // The observed candles endpoint does not include candles.cursor.
        // A short page is not evidence that ISS exhausted the query.
        (PageEnd::Next(label(&next.to_string())), None)
    };

    let (open, high, low, close, volume, begin, end_at) = (
        table.column("open")?,
        table.column("high")?,
        table.column("low")?,
        table.column("close")?,
        table.column("volume")?,
        table.column("begin")?,
        table.column("end")?,
    );
    let mut candles = Vec::new();
    let mut previous = None;
    for row in table.rows {
        let stamp = |i: usize| {
            let raw = row[i]
                .as_str()
                .ok_or_else(|| malformed("missing ISS timestamp"))?;
            let local = NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                .map_err(|_| malformed("invalid ISS timestamp"))?;
            listing
                .native
                .market_offset
                .from_local_datetime(&local)
                .single()
                .map(|t| t.timestamp())
                .ok_or_else(|| malformed("ambiguous ISS timestamp"))
        };
        let source_time = stamp(begin)?;
        if previous.is_some_and(|p| p >= source_time) {
            return Err(malformed("ISS candle page not strictly ascending"));
        }
        previous = Some(source_time);
        if !request.range().contains_time(source_time) {
            continue;
        } // ISS date filters are coarser.
        let slot = request
            .slot_at(source_time)
            .ok_or_else(|| malformed("ISS candle outside declared slots"))?;
        let source_end = stamp(end_at)?;
        if !slot.contains_time(source_end) {
            return Err(malformed("ISS candle end outside declared slot"));
        }
        let decimal = |i: usize| iss_decimal(&row[i]);
        let values = Ohlcv {
            open: decimal(open)?,
            high: decimal(high)?,
            low: decimal(low)?,
            close: decimal(close)?,
            volume: decimal(volume)?,
        };
        if !values.valid() {
            return Err(malformed("inconsistent ISS OHLCV"));
        }
        candles.push(Candle {
            slot,
            values,
            finality: policy.classify(slot, response.received_at, listing.capability.freshness),
            provenance: Provenance {
                scope: request.scope().clone(),
                native_id: label(&source_time.to_string()),
                native_revision: None,
                observed_at: response.received_at,
                source_time: Some(source_time),
                source_end: Some(source_end),
                freshness: listing.capability.freshness,
            },
        });
    }
    Ok(DecodedHistory {
        page: HistoryPage {
            series: request.series().clone(),
            scope: request.scope().clone(),
            requested: request.range(),
            cursor: cursor.cloned(),
            end,
            candles,
        },
        received_at: response.received_at,
        raw_rows: count,
        cursor_total,
    })
}
