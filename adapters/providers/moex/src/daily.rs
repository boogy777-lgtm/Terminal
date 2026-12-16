use crate::{iss_decimal, label, malformed, DecodedHistory, IssListing, Moex, PublicIss, Table};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone as _, Utc};
use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};
use terminal_domain::identity::catalog::{Catalog, CatalogInstrument};
use terminal_domain::{validate_daily_bars, Bar, SeriesError, MAX_BARS};
use ureq::http::{uri::PathAndQuery, Uri};

use crate::public_iss::HOST;
const TQBR_PATH: &str = "/iss/engines/stock/markets/shares/boards/TQBR/securities/";
const METADATA_QUERY: &str = "iss.meta=off&iss.only=securities&securities.columns=SECID,BOARDID,MINSTEP,LOTSIZE,CURRENCYID,SECTYPE";
const MAX_PAGES: usize = 12;
const MAX_DAYS: u64 = 730;
const DAILY_SETTLEMENT_GRACE_SECONDS: u32 = 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyHistory {
    pub series: String,
    /// Observed bars and their finality under the selected local policy.
    pub bars: Vec<(Bar, Finality)>,
    /// UTC Unix seconds at receipt of the terminal response.
    pub received_at: i64,
}

impl DailyHistory {
    /// Only observations final under the selected policy may be reconciled.
    pub fn final_bars(&self) -> impl Iterator<Item = &Bar> {
        self.bars
            .iter()
            .filter_map(|(bar, finality)| match finality {
                Finality::Final => Some(bar),
                Finality::Provisional => None,
            })
    }
}

#[derive(Debug)]
pub enum DailyHistoryError {
    Symbol,
    Date(&'static str),
    DateOrder,
    RangeLimit,
    BeforeFixedMoscowOffset,
    UnclosedDate,
    SystemClock,
    HttpsSetup(ureq::Error),
    Provider(ProviderError),
    Pagination,
    NoBars,
    TooManyBars,
    Amount { date: String, field: &'static str },
    DailySeries(SeriesError),
}

impl fmt::Display for DailyHistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Symbol => f.write_str("expected an uppercase MOEX TQBR SECID"),
            Self::Date(field) => write!(f, "invalid {field} date: expected YYYY-MM-DD"),
            Self::DateOrder => f.write_str("from date must not follow through date"),
            Self::RangeLimit => {
                write!(f, "MOEX daily range is limited to {MAX_DAYS} calendar days")
            }
            Self::BeforeFixedMoscowOffset => f.write_str(
                "TQBR daily history uses Moscow UTC+03:00; from must be on or after 2014-10-27",
            ),
            Self::UnclosedDate => {
                f.write_str("through date must not be later than today in Moscow")
            }
            Self::SystemClock => f.write_str("system clock cannot provide a valid UTC time"),
            Self::HttpsSetup(error) => {
                write!(f, "cannot configure the MOEX HTTPS trust anchor: {error}")
            }
            Self::Provider(error) => write!(f, "MOEX ISS daily request failed: {error}"),
            Self::Pagination => f.write_str("MOEX ISS pagination was incomplete or inconsistent"),
            Self::NoBars => {
                f.write_str("MOEX ISS returned no TQBR daily bars for the requested range")
            }
            Self::TooManyBars => write!(
                f,
                "MOEX ISS returned more than {MAX_BARS} daily bars; narrow the range"
            ),
            Self::Amount { date, field } => write!(
                f,
                "MOEX ISS {field} on {date} is not exactly representable in the daily series"
            ),
            Self::DailySeries(error) => write!(f, "invalid MOEX ISS daily series: {error}"),
        }
    }
}

impl std::error::Error for DailyHistoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::HttpsSetup(error) => Some(error),
            Self::Provider(error) => Some(error),
            Self::DailySeries(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ProviderError> for DailyHistoryError {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

/// Read observed daily candles for one TQBR SECID, inclusive.
///
/// Exhausts ISS pagination, but does not infer a holiday, suspension, or
/// calendar completeness from missing dates. Each observed Moscow civil day is
/// final under a local elapsed-day policy one hour after its end; this does not
/// establish exchange finality. No credentials or proxy trust.
pub fn daily_tqbr(
    symbol: &str,
    from: &str,
    through: &str,
) -> Result<DailyHistory, DailyHistoryError> {
    let window = DailyWindow::new(symbol, from, through, SystemTime::now())?;
    read_daily(
        window,
        PublicIss::new().map_err(DailyHistoryError::HttpsSetup)?,
    )
}

/// Prepare an observed TQBR listing for a caller-supplied, exhaustive schedule.
///
/// The dates must come from an independent calendar or availability plan, not
/// from ISS candle rows. This fetches metadata only; it does not fetch history
/// or establish access, storage rights, or realtime delivery.
pub fn prepare_daily_tqbr(
    symbol: &str,
    dates: &[&str],
    settlement_grace_seconds: u32,
) -> Result<PreparedDaily<PublicIss>, DailyHistoryError> {
    PreparedDaily::prepare(
        symbol,
        dates,
        settlement_grace_seconds,
        SystemTime::now(),
        PublicIss::new().map_err(DailyHistoryError::HttpsSetup)?,
    )
}

/// Catalog-bound provider and request for independently scheduled daily slots.
pub struct PreparedDaily<T: ReadTransport> {
    provider: Moex<T>,
    request: HistoryRequest,
}

impl<T: ReadTransport> PreparedDaily<T> {
    /// Validate the schedule and fetch listing metadata without reading candles.
    pub fn prepare(
        symbol: &str,
        dates: &[&str],
        settlement_grace_seconds: u32,
        now: SystemTime,
        transport: T,
    ) -> Result<Self, DailyHistoryError> {
        let (&first, &last) = dates
            .first()
            .zip(dates.last())
            .ok_or(DailyHistoryError::Date("dates"))?;
        if dates.len() > MAX_DAYS as usize {
            return Err(DailyHistoryError::RangeLimit);
        }
        let parsed = dates
            .iter()
            .map(|date| parse_date(date, "dates"))
            .collect::<Result<Vec<_>, _>>()?;
        if parsed.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(DailyHistoryError::DateOrder);
        }
        let mut window = DailyWindow::new(symbol, first, last, now)?;
        window.admissible_days = parsed
            .iter()
            .map(|date| {
                let offset = usize::try_from(date.signed_duration_since(parsed[0]).num_days())
                    .expect("ordered dates");
                window.admissible_days[offset]
            })
            .collect();
        prepare_window(
            window,
            transport,
            FinalityPolicy::CalendarElapsed {
                settlement_grace_seconds,
            },
        )
    }

    pub fn provider(&self) -> &Moex<T> {
        &self.provider
    }

    pub fn request(&self) -> &HistoryRequest {
        &self.request
    }

    pub fn finality_policy(&self) -> FinalityPolicy {
        self.provider.finality
    }

    pub fn catalog(&self) -> &Catalog {
        self.provider
            .catalog
            .as_ref()
            .expect("prepared daily provider is catalog-bound")
    }

    /// Convert a candle from this request to the exact scale-4 daily bar.
    /// Slot and scope are checked; they do not prove the candle's origin.
    pub fn bar(&self, candle: &Candle) -> Result<Bar, DailyHistoryError> {
        if candle.provenance.scope != *self.request.scope()
            || self.request.slot_at(candle.slot.start()) != Some(candle.slot)
        {
            return Err(ProviderError::InvalidRequest(
                "candle does not belong to prepared daily request".into(),
            )
            .into());
        }
        daily_bar(candle)
    }

    /// Read all pages using this independently supplied schedule and policy.
    pub fn read_history(&self) -> Result<DailyHistory, DailyHistoryError> {
        read_prepared(self)
    }
}

fn valid_symbol(symbol: &str) -> bool {
    let bytes = symbol.as_bytes();
    (1..=32).contains(&bytes.len())
        && (bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Construct the exact daily identity without network access or catalog admission.
pub fn daily_tqbr_series(symbol: &str) -> Result<SeriesId, DailyHistoryError> {
    if !valid_symbol(symbol) {
        return Err(DailyHistoryError::Symbol);
    }
    let mut series = SeriesId::stock("MOEX", "TQBR", symbol, "moex.iss").expect("validated SECID");
    series.shape.price_unit = PriceUnit::Currency(label("RUB"));
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: label("moex-tqbr-moscow-civil-day"),
        version: 1,
    });
    Ok(series)
}

fn unix_seconds(time: SystemTime) -> Result<i64, DailyHistoryError> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .ok_or(DailyHistoryError::SystemClock)
}

fn moscow() -> FixedOffset {
    FixedOffset::east_opt(3 * 3_600).expect("Moscow standard offset")
}

fn parse_date(value: &str, field: &'static str) -> Result<NaiveDate, DailyHistoryError> {
    TradingDate::new(value).map_err(|_| DailyHistoryError::Date(field))?;
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| DailyHistoryError::Date(field))
}

struct DailyWindow {
    series: SeriesId,
    admissible_days: Vec<TimeRange>,
    range: TimeRange,
}

impl DailyWindow {
    fn new(
        symbol: &str,
        from: &str,
        through: &str,
        now: SystemTime,
    ) -> Result<Self, DailyHistoryError> {
        let series = daily_tqbr_series(symbol)?;
        let from = parse_date(from, "from")?;
        let through = parse_date(through, "through")?;
        if from > through {
            return Err(DailyHistoryError::DateOrder);
        }
        let zone = moscow();
        let today = DateTime::<Utc>::from_timestamp(unix_seconds(now)?, 0)
            .ok_or(DailyHistoryError::SystemClock)?
            .with_timezone(&zone)
            .date_naive();
        if through > today {
            return Err(DailyHistoryError::UnclosedDate);
        }
        if from < NaiveDate::from_ymd_opt(2014, 10, 27).expect("fixed Moscow offset date") {
            return Err(DailyHistoryError::BeforeFixedMoscowOffset);
        }
        let days = u64::try_from(through.signed_duration_since(from).num_days() + 1)
            .expect("ordered dates");
        if days > MAX_DAYS {
            return Err(DailyHistoryError::RangeLimit);
        }
        let start = zone
            .from_local_datetime(&from.and_hms_opt(0, 0, 0).expect("midnight"))
            .single()
            .expect("fixed offset")
            .timestamp();
        let end = start + i64::try_from(days).expect("bounded days") * 86_400;
        // These are admissible timestamp windows, NOT an expected-bar calendar.
        // The daily reader never feeds them into the backfill coverage checker.
        let admissible_days = (0..days)
            .map(|n| {
                let at = start + i64::try_from(n).expect("bounded days") * 86_400;
                TimeRange::new(at, at + 86_400).expect("one day")
            })
            .collect();
        let range = TimeRange::new(start, end).expect("positive date range");
        Ok(Self {
            series,
            admissible_days,
            range,
        })
    }
}

fn catalog_for_daily(
    series: &SeriesId,
    range: TimeRange,
    response: &ReadResponse,
) -> Result<(Catalog, ProviderSymbolMapping), ProviderError> {
    response.require_success()?;
    let body: serde_json::Value =
        serde_json::from_str(&response.body).map_err(|_| malformed("invalid ISS metadata JSON"))?;
    let table = Table::read(&body["securities"])?;
    let [row] = table.rows else {
        return Err(malformed("ISS metadata requires exactly one security"));
    };
    let field =
        |name| -> Result<&serde_json::Value, ProviderError> { Ok(&row[table.column(name)?]) };
    let text = |name| -> Result<&str, ProviderError> {
        field(name)?
            .as_str()
            .ok_or_else(|| malformed(&format!("invalid ISS metadata {name}")))
    };
    if text("SECID")? != series.shape.instrument.code.as_str()
        || text("BOARDID")? != "TQBR"
        || !matches!(text("CURRENCYID")?, "SUR" | "RUB")
        || !matches!(text("SECTYPE")?, "1" | "2")
    {
        return Err(malformed(
            "ISS metadata does not identify a supported TQBR RUB share",
        ));
    }
    let number = |name| -> Result<Decimal, ProviderError> {
        let parsed = iss_decimal(field(name)?)
            .map_err(|_| malformed(&format!("invalid ISS metadata {name}")))?;
        if parsed <= Decimal::ZERO {
            return Err(malformed(&format!("nonpositive ISS metadata {name}")));
        }
        Ok(parsed)
    };
    let price_step = number("MINSTEP")?;
    let quantity_step = number("LOTSIZE")?;
    if quantity_step.scale() != 0 {
        return Err(malformed("ISS metadata LOTSIZE is not integral"));
    }
    let instrument = series.shape.instrument.clone();
    let mut catalog = Catalog::default();
    catalog
        .insert_instrument(CatalogInstrument {
            terms: InstrumentTerms {
                instrument: instrument.clone(),
                display_symbol: instrument.code.clone(),
                base: None,
                quote: label("RUB"),
                calendar: series.shape.calendar.clone().expect("daily calendar"),
                price_step,
                quantity_step,
                contract_size: None,
            },
            price_unit: series.shape.price_unit.clone(),
            quantity_unit: QuantityUnit::Shares,
            fields: Default::default(),
        })
        .map_err(|error| malformed(&format!("ISS catalog instrument: {error}")))?;
    // This bounded mapping authorizes this read only; current metadata does
    // not establish historical terms, symbol changes, or uninterrupted listing.
    let mapping = ProviderSymbolMapping {
        provider: label("moex.iss"),
        symbol: instrument.code.clone(),
        instrument,
        version: 1,
        valid: range,
    };
    catalog
        .insert_mapping(mapping.clone())
        .map_err(|error| malformed(&format!("ISS catalog mapping: {error}")))?;
    Ok((catalog, mapping))
}

fn read_daily(
    window: DailyWindow,
    transport: impl ReadTransport,
) -> Result<DailyHistory, DailyHistoryError> {
    // Admissible civil slots classify observed rows only: they are not an
    // expected trading schedule and must not be used to claim coverage.
    prepare_window(
        window,
        transport,
        FinalityPolicy::CalendarElapsed {
            settlement_grace_seconds: DAILY_SETTLEMENT_GRACE_SECONDS,
        },
    )?
    .read_history()
}

fn read_prepared<T: ReadTransport>(
    prepared: &PreparedDaily<T>,
) -> Result<DailyHistory, DailyHistoryError> {
    let PreparedDaily {
        provider: moex,
        request,
    } = prepared;
    let series = request.series();
    let mut cursor = None;
    let mut pagination = None;
    let mut bars: Vec<(Bar, Finality)> = Vec::new();
    for _ in 0..MAX_PAGES {
        let DecodedHistory {
            page,
            received_at,
            raw_rows,
            cursor_total,
        } = moex.history(request, cursor.as_ref())?;
        if raw_rows != page.candles.len()
            || pagination.is_some_and(|previous| previous != cursor_total)
        {
            return Err(DailyHistoryError::Pagination);
        }
        pagination = Some(cursor_total);
        if page.candles.len() > MAX_BARS - bars.len() {
            return Err(DailyHistoryError::TooManyBars);
        }
        for candle in page.candles {
            let bar = daily_bar(&candle)?;
            if bars
                .last()
                .is_some_and(|(previous, _)| previous.date >= bar.date)
            {
                return Err(DailyHistoryError::Pagination);
            }
            bars.push((bar, candle.finality));
        }
        match page.end {
            PageEnd::Next(next) => cursor = Some(next),
            PageEnd::End(Terminator::VerifiedCursor | Terminator::EmptyOffsetProbe) => {
                if bars.is_empty() {
                    return Err(DailyHistoryError::NoBars);
                }
                let values: Vec<_> = bars.iter().map(|(bar, _)| bar.clone()).collect();
                validate_daily_bars(&values).map_err(DailyHistoryError::DailySeries)?;
                return Ok(DailyHistory {
                    series: series.key(),
                    bars,
                    received_at,
                });
            }
            _ => return Err(DailyHistoryError::Pagination),
        }
    }
    Err(DailyHistoryError::Pagination)
}

fn prepare_window<T: ReadTransport>(
    window: DailyWindow,
    transport: T,
    finality: FinalityPolicy,
) -> Result<PreparedDaily<T>, DailyHistoryError> {
    let DailyWindow {
        series,
        admissible_days,
        range,
    } = window;
    let connection = Connection {
        id: label("public-tqbr"),
        endpoint_profile: label("iss-moex-com"),
        credential_reference: None,
        quota_scope: None,
    };
    let scope = StreamScope {
        connection: connection.id.clone(),
        stream: label("daily"),
        epoch: 0,
        mapping_version: 1,
    };
    let metadata = transport.get(&ReadRequest {
        path_and_query: format!(
            "{TQBR_PATH}{}.json?{METADATA_QUERY}",
            series.shape.instrument.code.as_str()
        ),
        connection: connection.clone(),
    })?;
    let (catalog, mapping) = catalog_for_daily(&series, range, &metadata)?;
    let request = HistoryRequest::new(series.clone(), scope, range, admissible_days)
        .expect("daily series and ordered admissible dates");
    let listing = HistoryListing {
        mapping,
        shape: series.shape.clone(),
        capability: Capability {
            operation: Operation::History,
            entitlement: Entitlement::Unknown,
            storage: Entitlement::Unknown,
            freshness: Freshness::Historical,
            available_range: None,
            basis: label("public-iss-tqbr-daily"),
        },
        native: IssListing {
            engine: label("stock"),
            market: label("shares"),
            candle_interval: 24,
            market_offset: moscow(),
        },
    };
    let moex = Moex::new_with_catalog(connection, vec![listing], transport, finality, catalog)?;
    Ok(PreparedDaily {
        provider: moex,
        request,
    })
}

fn daily_bar(candle: &Candle) -> Result<Bar, DailyHistoryError> {
    let date = DateTime::<Utc>::from_timestamp(candle.slot.start(), 0)
        .expect("validated daily slot")
        .with_timezone(&moscow())
        .format("%Y-%m-%d")
        .to_string();
    let scaled = |value: Decimal, scale: u8, field| {
        scale
            .checked_sub(value.scale())
            .and_then(|scale| {
                value
                    .coefficient()
                    .checked_mul(10_i128.pow(u32::from(scale)))
            })
            .and_then(|value| i64::try_from(value).ok())
            .ok_or_else(|| DailyHistoryError::Amount {
                date: date.clone(),
                field,
            })
    };
    let prices = candle.values;
    Ok(Bar {
        open: scaled(prices.open, 4, "open")?,
        high: scaled(prices.high, 4, "high")?,
        low: scaled(prices.low, 4, "low")?,
        close: scaled(prices.close, 4, "close")?,
        volume: scaled(prices.volume, 0, "volume")?,
        date,
    })
}

fn daily_uri(relative: &str) -> Result<Uri, ProviderError> {
    let path: PathAndQuery = relative
        .parse()
        .map_err(|_| ProviderError::InvalidRequest("invalid ISS path".into()))?;
    let tail = path.path().strip_prefix(TQBR_PATH);
    let candles = tail
        .and_then(|tail| tail.strip_suffix("/candles.json"))
        .is_some_and(valid_symbol)
        && path.query().is_some();
    let metadata = tail
        .and_then(|tail| tail.strip_suffix(".json"))
        .is_some_and(valid_symbol)
        && path.query() == Some(METADATA_QUERY);
    if !candles && !metadata {
        return Err(ProviderError::InvalidRequest(
            "not an allowed TQBR URL".into(),
        ));
    }
    Uri::builder()
        .scheme("https")
        .authority(HOST)
        .path_and_query(path)
        .build()
        .map_err(|_| ProviderError::InvalidRequest("invalid ISS URL".into()))
}

impl ReadTransport for PublicIss {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        if request.connection.credential_reference.is_some() {
            return Err(ProviderError::InvalidRequest(
                "public MOEX history does not accept credentials".into(),
            ));
        }
        self.get_uri(daily_uri(&request.path_and_query)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    };

    fn clock(instant: &str) -> SystemTime {
        UNIX_EPOCH
            + Duration::from_secs(DateTime::parse_from_rfc3339(instant).unwrap().timestamp() as u64)
    }

    #[test]
    fn moscow_rollover_accepts_today_but_not_tomorrow_and_validates_symbol() {
        let day = "2026-12-14";
        let before_midnight = clock("2026-12-14T20:59:59Z");
        let current = DailyWindow::new("SBER", day, day, before_midnight).unwrap();
        assert!(unix_seconds(before_midnight).unwrap() < current.range.end());
        assert!(matches!(
            DailyWindow::new("SBER", "2026-12-15", "2026-12-15", before_midnight),
            Err(DailyHistoryError::UnclosedDate)
        ));
        let midnight = clock("2026-12-14T21:00:00Z");
        let window = DailyWindow::new("SBER", day, day, midnight).unwrap();
        assert_eq!(window.range.end(), unix_seconds(midnight).unwrap());
        assert_eq!(window.admissible_days, [window.range]);
        for symbol in [
            "sber",
            "",
            "../SBER",
            "SBER@MISX",
            "SBER%2F",
            "SBER?x=y",
            "SBER ",
        ] {
            assert!(matches!(
                DailyWindow::new(symbol, day, day, midnight),
                Err(DailyHistoryError::Symbol)
            ));
        }
        for date in ["2026-12-1", "2026-02-29", "2026-12-14 ", "+2026-12-14"] {
            assert!(matches!(
                DailyWindow::new("SBER", date, day, midnight),
                Err(DailyHistoryError::Date("from"))
            ));
        }
        assert!(matches!(
            DailyWindow::new("SBER", day, "2026-12-13", midnight),
            Err(DailyHistoryError::DateOrder)
        ));
        assert!(matches!(
            DailyWindow::new("SBER", "2023-12-14", day, midnight),
            Err(DailyHistoryError::RangeLimit)
        ));
    }

    #[test]
    fn transport_is_pinned_to_tqbr_plus_bundle_and_disallows_redirects() {
        let url = daily_uri(&format!("{TQBR_PATH}SBER/candles.json?interval=24")).unwrap();
        assert_eq!(url.authority().unwrap().as_str(), HOST);
        assert_eq!(url.scheme_str(), Some("https"));
        let metadata_url = daily_uri(&format!("{TQBR_PATH}SBER.json?{METADATA_QUERY}")).unwrap();
        assert_eq!(metadata_url.authority().unwrap().as_str(), HOST);
        for invalid in [
            "https://example.org/candles.json",
            "//example.org/candles.json",
            "/iss/engines/stock/markets/shares/boards/TQTF/securities/SBER/candles.json?interval=24",
            "/iss/engines/stock/markets/shares/boards/TQBR/securities/../candles.json?interval=24",
            "/iss/engines/stock/markets/shares/boards/TQBR/securities/SBER.json?other=1",
            "/iss/engines/stock/markets/shares/boards/TQBR/securities/../SBER.json?iss.meta=off",
        ] {
            assert!(daily_uri(invalid).is_err());
        }
    }

    #[test]
    fn public_daily_transport_rejects_credentials_before_request() {
        let transport = PublicIss::new().unwrap();
        let request = ReadRequest {
            path_and_query: format!("{TQBR_PATH}SBER/candles.json?interval=24"),
            connection: Connection {
                id: label("public-tqbr"),
                endpoint_profile: label("iss-moex-com"),
                credential_reference: Some(label("not-public")),
                quota_scope: None,
            },
        };
        assert!(matches!(
            transport.get(&request),
            Err(ProviderError::InvalidRequest(_))
        ));
    }

    struct Fixture(Mutex<VecDeque<(usize, String, i64)>>);
    impl ReadTransport for Fixture {
        fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
            if request.path_and_query == format!("{TQBR_PATH}SBER.json?{METADATA_QUERY}") {
                return Ok(metadata_response(metadata()));
            }
            let (start, body, received_at) =
                self.0.lock().unwrap().pop_front().expect("unexpected page");
            assert_eq!(request.path_and_query, format!("{TQBR_PATH}SBER/candles.json?from=2025-03-10&till=2025-03-12&interval=24&start={start}&iss.meta=off"));
            Ok(ReadResponse {
                status: 200,
                retry_after_seconds: None,
                received_at,
                body,
            })
        }
    }

    fn metadata() -> Value {
        json!({
            "securities": {
                "columns": ["SECID", "BOARDID", "MINSTEP", "LOTSIZE", "CURRENCYID", "SECTYPE"],
                "data": [["SBER", "TQBR", 0.01, 1, "SUR", "1"]]
            }
        })
    }

    fn metadata_response(value: Value) -> ReadResponse {
        ReadResponse {
            status: 200,
            retry_after_seconds: None,
            received_at: 10,
            body: value.to_string(),
        }
    }

    #[test]
    fn catalog_uses_exact_observed_terms_and_shared_identity() {
        let window = fixture_window();
        let series = daily_tqbr_series("SBER").unwrap();
        assert_eq!(series, window.series);
        assert_eq!(
            series.key(),
            "series/1/4:MOEX4:TQBR4:SBER5:stock7:candles5:trade8:currency3:RUB5:share3:raw8:calendar3:day1:18:calendar26:moex-tqbr-moscow-civil-day1:18:provider8:moex.iss"
        );
        assert!(daily_tqbr_series("../SBER").is_err());
        let mut data = metadata();
        data["securities"]["data"][0][2] =
            serde_json::from_str("0.000000000000000000123456789").unwrap();
        data["securities"]["data"][0][3] = json!(10);
        data["securities"]["data"][0][5] = json!("2");
        let (catalog, mapping) =
            catalog_for_daily(&series, window.range, &metadata_response(data)).unwrap();
        let item = catalog.instrument(&series.shape.instrument).unwrap();
        assert_eq!(
            item.terms.price_step,
            "0.000000000000000000123456789".parse().unwrap()
        );
        assert_eq!(item.terms.quantity_step, "10".parse().unwrap());
        assert_eq!(mapping.symbol.as_str(), "SBER");
        assert_eq!(mapping.valid, window.range);
        assert_eq!(
            catalog.mapping_for_range(&mapping.provider, &mapping.instrument, 1, window.range),
            Some(&mapping)
        );
    }

    #[test]
    fn metadata_rejects_missing_ambiguous_mismatched_and_unsupported_rows() {
        let window = fixture_window();
        let good = metadata();
        let reject = |value| {
            assert!(
                catalog_for_daily(&window.series, window.range, &metadata_response(value)).is_err()
            );
        };
        let mut v = good.clone();
        v["securities"]["data"] = json!([]);
        reject(v);
        let mut v = good.clone();
        v["securities"]["data"] = json!([
            ["SBER", "TQBR", 0.01, 1, "SUR", "1"],
            ["SBER", "TQBR", 0.01, 1, "SUR", "1"]
        ]);
        reject(v);
        for (index, bad) in [
            (0, json!("GAZP")),
            (1, json!("TQTF")),
            (2, json!(0)),
            (2, Value::Null),
            (2, json!("0.01")),
            (3, json!(0)),
            (3, json!(1.5)),
            (4, json!("USD")),
            (5, json!("3")),
            (5, Value::Null),
        ] {
            let mut v = good.clone();
            v["securities"]["data"][0][index] = bad;
            reject(v);
        }
        let mut v = good.clone();
        v["securities"]["columns"][1] = json!("SECID");
        reject(v);
        let mut v = good;
        v["securities"]["columns"][2] = json!("UNKNOWN");
        reject(v);
        let mut error = metadata_response(metadata());
        error.status = 503;
        assert!(catalog_for_daily(&window.series, window.range, &error).is_err());
        error.status = 200;
        error.body = "{".into();
        assert!(catalog_for_daily(&window.series, window.range, &error).is_err());
    }

    #[test]
    fn bad_metadata_stops_before_candles() {
        struct InvalidMetadata(Arc<Mutex<Vec<String>>>);
        impl ReadTransport for InvalidMetadata {
            fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
                self.0.lock().unwrap().push(request.path_and_query.clone());
                let mut value = metadata();
                value["securities"]["data"][0][5] = json!("3");
                Ok(metadata_response(value))
            }
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        assert!(read_daily(fixture_window(), InvalidMetadata(requests.clone())).is_err());
        assert_eq!(
            *requests.lock().unwrap(),
            [format!("{TQBR_PATH}SBER.json?{METADATA_QUERY}")]
        );
    }

    fn fixture_window() -> DailyWindow {
        DailyWindow::new(
            "SBER",
            "2025-03-10",
            "2025-03-12",
            clock("2025-03-13T04:00:00Z"),
        )
        .unwrap()
    }
    fn fixture_body() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/sber-tqbr-daily.json")).unwrap()
    }
    fn empty_page() -> Value {
        let mut empty = fixture_body();
        empty["candles"]["data"] = json!([]);
        empty
    }
    fn fixture(pages: impl IntoIterator<Item = (usize, Value, i64)>) -> Fixture {
        Fixture(Mutex::new(
            pages
                .into_iter()
                .map(|(start, body, at)| (start, body.to_string(), at))
                .collect(),
        ))
    }

    #[test]
    fn legacy_admissible_days_remain_unconfirmed() {
        let prepared = prepare_window(
            fixture_window(),
            fixture([(0, fixture_body(), 2_000_000_000)]),
            FinalityPolicy::Unconfirmed,
        )
        .unwrap();
        let page = prepared
            .provider()
            .get_history(prepared.request(), None)
            .unwrap();
        assert!(page
            .candles
            .iter()
            .all(|candle| candle.finality == Finality::Provisional));
    }

    #[test]
    fn sparse_trading_dates_are_not_filled_and_terminal_receipt_is_preserved() {
        let mut body = fixture_body();
        body["candles"]["data"].as_array_mut().unwrap().remove(1);
        let window = fixture_window();
        let key = window.series.key();
        let received_at = unix_seconds(clock("2025-03-13T04:00:00Z")).unwrap();
        let history = read_daily(
            window,
            fixture([(0, body, received_at), (2, empty_page(), received_at + 10)]),
        )
        .unwrap();
        assert_eq!(history.series, key);
        assert_eq!(history.received_at, received_at + 10);
        assert_eq!(
            history
                .bars
                .iter()
                .map(|(bar, _)| bar.date.as_str())
                .collect::<Vec<_>>(),
            ["2025-03-10", "2025-03-12"]
        );
        assert_eq!(history.bars[0].0.close, 3_175_700);
        assert_eq!(history.bars[0].0.volume, 39_315_360);
        assert!(history.bars.iter().all(|(_, f)| *f == Finality::Final));
        assert_eq!(history.final_bars().count(), 2);
    }

    #[test]
    fn observed_days_mature_only_after_moscow_midnight_and_grace() {
        for (instant, expected) in [
            ("2025-03-12T20:59:59Z", Finality::Provisional),
            ("2025-03-12T21:59:59Z", Finality::Provisional),
            ("2025-03-12T22:00:00Z", Finality::Final),
        ] {
            let now = clock(instant);
            let window = DailyWindow::new("SBER", "2025-03-10", "2025-03-12", now).unwrap();
            let received_at = unix_seconds(now).unwrap();
            let history = read_daily(
                window,
                fixture([
                    (0, fixture_body(), received_at),
                    (3, empty_page(), received_at),
                ]),
            )
            .unwrap();
            assert_eq!(history.bars.last().unwrap().0.date, "2025-03-12");
            assert_eq!(
                history.bars.iter().map(|(_, f)| *f).collect::<Vec<_>>(),
                [Finality::Final, Finality::Final, expected]
            );
            assert_eq!(
                history.final_bars().count(),
                if expected == Finality::Final { 3 } else { 2 }
            );
        }
    }

    #[test]
    fn repeats_truncation_empty_data_and_inexact_volume_fail_without_partial_output() {
        let body = fixture_body();
        assert!(matches!(
            read_daily(
                fixture_window(),
                fixture([(0, body.clone(), 10), (3, body.clone(), 20)])
            ),
            Err(DailyHistoryError::Pagination)
        ));
        let mut trunc = body.clone();
        trunc["candles.cursor"] =
            json!({ "columns": ["INDEX", "TOTAL", "PAGESIZE"], "data": [[0, 4, 4]] });
        assert!(matches!(
            read_daily(fixture_window(), fixture([(0, trunc, 10)])),
            Err(DailyHistoryError::Provider(ProviderError::InvalidResponse(
                _
            )))
        ));
        assert!(matches!(
            read_daily(fixture_window(), fixture([(0, empty_page(), 10)])),
            Err(DailyHistoryError::NoBars)
        ));
        let mut frac_volume = body;
        frac_volume["candles"]["data"][0][5] = json!(1.125);
        assert!(matches!(
            read_daily(fixture_window(), fixture([(0, frac_volume, 10)])),
            Err(DailyHistoryError::Amount {
                field: "volume",
                ..
            })
        ));
    }
}
