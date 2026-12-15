//! Finam Trade API REST v1 `MarketDataService.Bars`. No account or order calls.
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeframe {
    M1,
    M5,
    M15,
    M30,
    H1,
    H2,
    H4,
    H8,
    Day,
    Week,
    Month,
    Quarter,
}

impl Timeframe {
    pub fn api_name(self) -> &'static str {
        match self {
            Self::M1 => "TIME_FRAME_M1",
            Self::M5 => "TIME_FRAME_M5",
            Self::M15 => "TIME_FRAME_M15",
            Self::M30 => "TIME_FRAME_M30",
            Self::H1 => "TIME_FRAME_H1",
            Self::H2 => "TIME_FRAME_H2",
            Self::H4 => "TIME_FRAME_H4",
            Self::H8 => "TIME_FRAME_H8",
            Self::Day => "TIME_FRAME_D",
            Self::Week => "TIME_FRAME_W",
            Self::Month => "TIME_FRAME_MN",
            Self::Quarter => "TIME_FRAME_QR",
        }
    }

    /// Published REST v1 maximum, not verified historical depth for a user.
    pub fn documented_depth_days(self) -> u32 {
        match self {
            Self::M1 => 7,
            Self::M5 | Self::M15 | Self::M30 | Self::H1 | Self::H2 | Self::H4 | Self::H8 => 30,
            Self::Day => 365,
            Self::Week | Self::Month | Self::Quarter => 365 * 5,
        }
    }

    fn matches(self, resolution: &Resolution) -> bool {
        let seconds = match self {
            Self::M1 => 60,
            Self::M5 => 300,
            Self::M15 => 900,
            Self::M30 => 1800,
            Self::H1 => 3600,
            Self::H2 => 7200,
            Self::H4 => 14400,
            Self::H8 => 28800,
            Self::Day => return calendar_resolution(resolution, "day"),
            Self::Week => return calendar_resolution(resolution, "week"),
            Self::Month => return calendar_resolution(resolution, "month"),
            Self::Quarter => return calendar_resolution(resolution, "quarter"),
        };
        matches!(resolution, Resolution::Seconds(step) if step.get() == seconds)
    }
}

fn calendar_resolution(resolution: &Resolution, kind: &str) -> bool {
    matches!(resolution, Resolution::Calendar(v) if v.id.as_str() == kind)
}

fn label(s: &str) -> Label {
    Label::new(s).expect("constant label")
}
fn malformed(reason: &str) -> ProviderError {
    ProviderError::InvalidResponse(reason.into())
}

pub struct Finam<T> {
    profiles: HistoryProfiles<Timeframe>,
    transport: T,
    finality: FinalityPolicy,
}

impl<T: ReadTransport> Finam<T> {
    pub fn new(
        connection: Connection,
        listings: Vec<HistoryListing<Timeframe>>,
        transport: T,
        finality: FinalityPolicy,
    ) -> Result<Self, ProviderError> {
        if listings.iter().any(|l| {
            !l.native.matches(&l.shape.resolution) || !valid_symbol(l.mapping.symbol.as_str())
        }) {
            return Err(ProviderError::InvalidRequest(
                "invalid Finam ticker@MIC or Bars timeframe".into(),
            ));
        }
        let profiles = HistoryProfiles::new(
            ProviderDefinition {
                id: label("finam.trade"),
                adapter_version: 1,
                transport_profile: label("trade-rest-v1-bars"),
                operations: vec![Operation::Resolve, Operation::History],
                settings: vec![
                    Setting {
                        key: label("endpoint_profile"),
                        required: true,
                        kind: SettingKind::Profile,
                    },
                    Setting {
                        key: label("credential_reference"),
                        required: true,
                        kind: SettingKind::CredentialReference,
                    },
                ],
            },
            connection,
            listings,
        )?;
        Ok(Self {
            profiles,
            transport,
            finality,
        })
    }

    fn history(
        &self,
        request: &HistoryRequest,
        cursor: Option<&Label>,
    ) -> Result<HistoryPage, ProviderError> {
        if cursor.is_some() {
            return Err(ProviderError::InvalidRequest(
                "Finam REST Bars has no page cursor".into(),
            ));
        }
        let listing = self.profiles.listing(request)?;
        if self.profiles.connection.credential_reference.is_none() {
            return Err(ProviderError::AuthRequired);
        }
        let instant = |unix| {
            DateTime::<Utc>::from_timestamp(unix, 0)
                .map(|t| url_component(&t.to_rfc3339_opts(SecondsFormat::Secs, true)))
                .ok_or_else(|| ProviderError::InvalidRequest("Finam time out of range".into()))
        };
        let from = instant(request.range().start())?;
        let to = instant(request.range().end())?;
        let symbol = url_component(listing.mapping.symbol.as_str());
        let frame = listing.native.api_name();
        let response = self.transport.get(&ReadRequest {
            path_and_query: format!("/v1/instruments/{symbol}/bars?timeframe={frame}&interval.start_time={from}&interval.end_time={to}"),
            connection: self.profiles.connection.clone(),
        })?;
        response.require_success()?;
        decode(&response, request, listing, self.finality)
    }
}

fn valid_symbol(symbol: &str) -> bool {
    symbol.split_once('@').is_some_and(|(ticker, mic)| {
        !ticker.is_empty()
            && ticker.chars().all(|c| !c.is_whitespace() && c != '/')
            && mic.len() == 4
            && mic
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    })
}

impl<T: ReadTransport> MarketDataProvider for Finam<T> {
    fn definition(&self) -> &ProviderDefinition {
        &self.profiles.definition
    }
    fn connection(&self) -> &Connection {
        &self.profiles.connection
    }
    fn describe_capabilities(&self, series: &SeriesId, at: i64) -> CapabilitySnapshot {
        let mut result = self.profiles.describe(series, at, |listing, at| {
            let verified = listing.capability.available_range?;
            let earliest =
                at.saturating_sub(i64::from(listing.native.documented_depth_days()) * 86_400);
            TimeRange::new(earliest.max(verified.start()), at.min(verified.end())).ok()
        });
        if self.profiles.connection.credential_reference.is_none() {
            for cap in &mut result.capabilities {
                cap.entitlement = Entitlement::AuthRequired;
            }
        }
        result
    }
    fn resolve_instrument(
        &self,
        symbol: &Label,
        at: i64,
    ) -> Result<ProviderSymbolMapping, ProviderError> {
        self.profiles.resolve(symbol, at)
    }
    fn get_history(
        &self,
        request: &HistoryRequest,
        cursor: Option<&Label>,
    ) -> Result<HistoryPage, ProviderError> {
        let result = self.history(request, cursor);
        self.profiles.observe(request.series(), &result);
        result
    }
    fn health(&self) -> Health {
        self.profiles.health()
    }
}

#[derive(Deserialize)]
struct Bars {
    symbol: String,
    bars: Vec<Bar>,
}

#[derive(Deserialize)]
struct Bar {
    timestamp: String,
    open: FinamDecimal,
    high: FinamDecimal,
    low: FinamDecimal,
    close: FinamDecimal,
    volume: FinamDecimal,
    #[serde(default)]
    is_data_snapshot: bool,
}

#[derive(Deserialize)]
struct FinamDecimal {
    value: String,
}

impl FinamDecimal {
    fn exact(&self) -> Result<Decimal, ProviderError> {
        self.value
            .parse()
            .map_err(|_| malformed("invalid exact Finam decimal"))
    }
}

fn decode(
    response: &ReadResponse,
    request: &HistoryRequest,
    listing: &HistoryListing<Timeframe>,
    policy: FinalityPolicy,
) -> Result<HistoryPage, ProviderError> {
    let rows: Bars = serde_json::from_str(&response.body)
        .map_err(|_| malformed("invalid Finam REST Bars shape"))?;
    if rows.symbol != listing.mapping.symbol.as_str() {
        return Err(malformed("Finam response symbol differs from request"));
    }
    let mut candles = Vec::with_capacity(rows.bars.len());
    for row in rows.bars {
        let stamp = DateTime::parse_from_rfc3339(&row.timestamp)
            .map_err(|_| malformed("invalid Finam RFC3339 bar start"))?;
        if stamp.timestamp_subsec_nanos() != 0 {
            return Err(malformed("Finam start not aligned to whole seconds"));
        }
        let start = stamp.timestamp();
        let slot = request
            .slot_at(start)
            .ok_or_else(|| malformed("Finam bar outside requested slots"))?;
        let values = Ohlcv {
            open: row.open.exact()?,
            high: row.high.exact()?,
            low: row.low.exact()?,
            close: row.close.exact()?,
            volume: row.volume.exact()?,
        };
        if !values.valid() {
            return Err(malformed("inconsistent Finam OHLCV"));
        }
        candles.push(Candle {
            slot,
            values,
            finality: if row.is_data_snapshot {
                Finality::Provisional
            } else {
                policy.classify(slot, response.received_at, listing.capability.freshness)
            },
            provenance: Provenance {
                scope: request.scope().clone(),
                native_id: label(&start.to_string()),
                native_revision: None,
                observed_at: response.received_at,
                source_time: Some(start),
                source_end: None,
                freshness: listing.capability.freshness,
            },
        });
    }
    candles.sort_unstable_by_key(|bar| bar.slot.start());
    if candles.windows(2).any(|p| p[0].slot == p[1].slot) {
        return Err(malformed("duplicate Finam Bars start in response"));
    }
    Ok(HistoryPage {
        series: request.series().clone(),
        scope: request.scope().clone(),
        requested: request.range(),
        cursor: None,
        end: PageEnd::End(Terminator::UnpaginatedResponse),
        candles,
    })
}
