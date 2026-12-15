use crate::{label, malformed, DecodedHistory, IssListing, Moex};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone as _, Utc};
use std::{
    fmt,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};
use terminal_domain::{validate_daily_bars, Bar, SeriesError, MAX_BARS};
use ureq::{
    http::{header, uri::PathAndQuery, Uri},
    tls::{Certificate, RootCerts, TlsConfig, TlsProvider},
    Agent,
};

const ROOT: &[u8] = include_bytes!("../../../../app/src/main/res/raw/russian_trusted_root_ca.pem");
const HOST: &str = "iss.moex.com";
const TQBR_PATH: &str = "/iss/engines/stock/markets/shares/boards/TQBR/securities/";
const MAX_PAGE_BYTES: u64 = 1_048_576;
const MAX_PAGES: usize = 12;
const MAX_DAYS: u64 = 730;
const REQUEST_TIME: Duration = Duration::from_secs(10);
const FETCH_TIME: Duration = Duration::from_secs(35);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyHistory {
    pub series: String,
    pub bars: Vec<Bar>,
    /// UTC Unix seconds at receipt of the terminal response.
    pub received_at: i64,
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
            Self::UnclosedDate => f.write_str("through date must be earlier than today in Moscow"),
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

/// Read observed, closed-date daily candles for one TQBR SECID, inclusive.
///
/// Exhausts ISS pagination, but does not infer a holiday, suspension, or
/// calendar completeness from missing dates. No credentials or proxy trust.
pub fn daily_tqbr(
    symbol: &str,
    from: &str,
    through: &str,
) -> Result<DailyHistory, DailyHistoryError> {
    let window = DailyWindow::new(symbol, from, through, SystemTime::now())?;
    read_daily(window, PublicTransport::new()?)
}

fn valid_symbol(symbol: &str) -> bool {
    let bytes = symbol.as_bytes();
    (1..=32).contains(&bytes.len())
        && (bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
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
        if !valid_symbol(symbol) {
            return Err(DailyHistoryError::Symbol);
        }
        let date = |value: &str, field| {
            TradingDate::new(value).map_err(|_| DailyHistoryError::Date(field))?;
            NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| DailyHistoryError::Date(field))
        };
        let from = date(from, "from")?;
        let through = date(through, "through")?;
        if from > through {
            return Err(DailyHistoryError::DateOrder);
        }
        let zone = moscow();
        let today = DateTime::<Utc>::from_timestamp(unix_seconds(now)?, 0)
            .ok_or(DailyHistoryError::SystemClock)?
            .with_timezone(&zone)
            .date_naive();
        if through >= today {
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
        let mut series =
            SeriesId::stock("MOEX", "TQBR", symbol, "moex.iss").expect("validated SECID");
        series.shape.price_unit = PriceUnit::Currency(label("RUB"));
        series.shape.quantity_unit = QuantityUnit::Shares;
        series.shape.adjustment = Adjustment::Raw;
        series.shape.calendar = Some(Versioned {
            id: label("moex-tqbr-moscow-civil-day"),
            version: 1,
        });
        Ok(Self {
            series,
            admissible_days,
            range,
        })
    }
}

fn read_daily(
    window: DailyWindow,
    transport: impl ReadTransport,
) -> Result<DailyHistory, DailyHistoryError> {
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
    let request = HistoryRequest::new(series.clone(), scope, range, admissible_days)
        .expect("daily series and ordered admissible dates");
    let instrument = series.shape.instrument.clone();
    let listing = HistoryListing {
        mapping: ProviderSymbolMapping {
            provider: label("moex.iss"),
            symbol: instrument.code.clone(),
            instrument,
            version: 1,
            valid: range,
        },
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
    let moex = Moex::new(
        connection,
        vec![listing],
        transport,
        FinalityPolicy::Unconfirmed,
    )?;
    let mut cursor = None;
    let mut pagination = None;
    let mut bars: Vec<Bar> = Vec::new();
    for _ in 0..MAX_PAGES {
        let DecodedHistory {
            page,
            received_at,
            raw_rows,
            cursor_total,
        } = moex.history(&request, cursor.as_ref())?;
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
            let bar = daily_bar(candle)?;
            if bars
                .last()
                .is_some_and(|previous| previous.date >= bar.date)
            {
                return Err(DailyHistoryError::Pagination);
            }
            bars.push(bar);
        }
        match page.end {
            PageEnd::Next(next) => cursor = Some(next),
            PageEnd::End(Terminator::VerifiedCursor | Terminator::EmptyOffsetProbe) => {
                if bars.is_empty() {
                    return Err(DailyHistoryError::NoBars);
                }
                validate_daily_bars(&bars).map_err(DailyHistoryError::DailySeries)?;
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

fn daily_bar(candle: Candle) -> Result<Bar, DailyHistoryError> {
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

struct PublicTransport {
    agent: Agent,
    deadline: Instant,
}

impl PublicTransport {
    fn new() -> Result<Self, DailyHistoryError> {
        let cert = Certificate::from_pem(ROOT).map_err(DailyHistoryError::HttpsSetup)?;
        let config = Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .max_redirects_will_error(true)
            .proxy(None)
            .http_status_as_error(false)
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::Rustls)
                    .root_certs(RootCerts::new_with_certs(&[cert]))
                    .disable_verification(false)
                    .build(),
            )
            .build();
        Ok(Self {
            agent: config.into(),
            deadline: Instant::now() + FETCH_TIME,
        })
    }
}

fn daily_uri(relative: &str) -> Result<Uri, ProviderError> {
    let path: PathAndQuery = relative
        .parse()
        .map_err(|_| ProviderError::InvalidRequest("invalid ISS path".into()))?;
    if !path
        .path()
        .strip_prefix(TQBR_PATH)
        .and_then(|tail| tail.strip_suffix("/candles.json"))
        .is_some_and(valid_symbol)
        || path.query().is_none()
    {
        return Err(ProviderError::InvalidRequest(
            "not a TQBR candle URL".into(),
        ));
    }
    Uri::builder()
        .scheme("https")
        .authority(HOST)
        .path_and_query(path)
        .build()
        .map_err(|_| ProviderError::InvalidRequest("invalid ISS URL".into()))
}

impl ReadTransport for PublicTransport {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
        if request.connection.credential_reference.is_some() {
            return Err(ProviderError::InvalidRequest(
                "public MOEX history does not accept credentials".into(),
            ));
        }
        let uri = daily_uri(&request.path_and_query)?;
        let timeout = self
            .deadline
            .saturating_duration_since(Instant::now())
            .min(REQUEST_TIME);
        if timeout.is_zero() {
            return Err(malformed("ISS daily request deadline exceeded"));
        }
        let mut response = self
            .agent
            .get(uri)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(|error| malformed(&format!("HTTPS exchange with {HOST}: {error}")))?;
        let status = response.status().as_u16();
        let retry_after_seconds = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let body = if status == 200 {
            response
                .body_mut()
                .with_config()
                .limit(MAX_PAGE_BYTES)
                .read_to_string()
                .map_err(|error| {
                    malformed(&format!(
                        "ISS response body (limit {MAX_PAGE_BYTES} bytes): {error}"
                    ))
                })?
        } else {
            String::new()
        };
        let received_at =
            unix_seconds(SystemTime::now()).map_err(|error| malformed(&error.to_string()))?;
        Ok(ReadResponse {
            status,
            retry_after_seconds,
            received_at,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::{collections::VecDeque, sync::Mutex};

    fn clock(instant: &str) -> SystemTime {
        UNIX_EPOCH
            + Duration::from_secs(DateTime::parse_from_rfc3339(instant).unwrap().timestamp() as u64)
    }

    #[test]
    fn moscow_rollover_uses_strict_inclusive_dates_and_validated_symbol() {
        let day = "2026-12-14";
        assert!(matches!(
            DailyWindow::new("SBER", day, day, clock("2026-12-14T20:59:59Z")),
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
        for invalid in [
            "https://example.org/candles.json",
            "//example.org/candles.json",
            "/iss/engines/stock/markets/shares/boards/TQTF/securities/SBER/candles.json?interval=24",
            "/iss/engines/stock/markets/shares/boards/TQBR/securities/../candles.json?interval=24",
        ] {
            assert!(daily_uri(invalid).is_err());
        }
        let client = PublicTransport::new().unwrap();
        let config = client.agent.config();
        assert!(config.https_only());
        assert_eq!(config.max_redirects(), 0);
        assert!(config.proxy().is_none());
        let tls = config.tls_config();
        assert_eq!(tls.provider(), TlsProvider::Rustls);
        assert!(!tls.disable_verification());
        match tls.root_certs() {
            RootCerts::Specific(roots) => {
                assert_eq!(roots.len(), 1);
                assert_eq!(roots[0].der(), Certificate::from_pem(ROOT).unwrap().der());
            }
            _ => panic!("must use only the bundled exchange root"),
        }
    }

    struct Fixture(Mutex<VecDeque<(usize, String, i64)>>);
    impl ReadTransport for Fixture {
        fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError> {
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
    fn sparse_trading_dates_are_not_filled_and_terminal_receipt_is_preserved() {
        let mut body = fixture_body();
        body["candles"]["data"].as_array_mut().unwrap().remove(1);
        let window = fixture_window();
        let key = window.series.key();
        let history = read_daily(window, fixture([(0, body, 10), (2, empty_page(), 20)])).unwrap();
        assert_eq!(history.series, key);
        assert_eq!(history.received_at, 20);
        assert_eq!(
            history
                .bars
                .iter()
                .map(|bar| bar.date.as_str())
                .collect::<Vec<_>>(),
            ["2025-03-10", "2025-03-12"]
        );
        assert_eq!(history.bars[0].close, 3_175_700);
        assert_eq!(history.bars[0].volume, 39_315_360);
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
