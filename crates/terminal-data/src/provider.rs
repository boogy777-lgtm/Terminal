use crate::{coverage::HistoryRequest, identity::*};
use std::{collections::BTreeMap, fmt, sync::Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operation {
    Resolve,
    History,
    Snapshot,
    Poll,
    Push,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    Unsupported(Operation),
    AuthRequired,
    NotEntitled,
    NotFound,
    Ambiguous(Vec<ProviderSymbolMapping>),
    Quota { retry_after_seconds: Option<u64> },
    Unavailable,
    InvalidRequest(String),
    InvalidResponse(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ProviderError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entitlement {
    Unknown,
    Granted,
    AuthRequired,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Unknown,
    Realtime,
    Delayed { seconds: u32 },
    Historical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Unverified,
    Available,
    Unavailable,
    AuthRequired,
    NotEntitled,
    RateLimited { retry_after_seconds: Option<u64> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDefinition {
    pub id: Label,
    pub adapter_version: u32,
    pub transport_profile: Label,
    pub operations: Vec<Operation>,
    pub settings: Vec<Setting>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub key: Label,
    pub required: bool,
    pub kind: SettingKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    Profile,
    CredentialReference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub id: Label,
    pub endpoint_profile: Label,
    pub credential_reference: Option<Label>,
    pub quota_scope: Option<Label>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    pub operation: Operation,
    pub entitlement: Entitlement,
    pub freshness: Freshness,
    /// Rights to store are independent of rights to access.
    pub storage: Entitlement,
    pub available_range: Option<TimeRange>,
    pub basis: Label,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilitySnapshot {
    pub series: SeriesId,
    pub connection: Label,
    pub checked_at: i64,
    pub capabilities: Vec<Capability>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputStatus {
    Ready,
    Disabled,
    NotApplicable,
    Unsupported,
    AccessUnknown,
    AuthRequired,
    NotEntitled,
    DelayNotAllowed,
    Missing,
    Stale,
    WarmingUp,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRequirement {
    pub shape: SeriesShape,
    pub operation: Operation,
    pub history: Option<TimeRange>,
    pub warmup_bars: usize,
    pub required: bool,
    pub require_realtime: bool,
}

impl InputRequirement {
    pub fn assess(
        &self,
        snapshot: &CapabilitySnapshot,
        verified_bars: usize,
        compatible_checkpoint: bool,
    ) -> InputStatus {
        if self.shape != snapshot.series.shape {
            return InputStatus::Unsupported;
        }
        let Some(cap) = snapshot
            .capabilities
            .iter()
            .find(|c| c.operation == self.operation)
        else {
            return InputStatus::Unsupported;
        };
        match cap.entitlement {
            Entitlement::AuthRequired => return InputStatus::AuthRequired,
            Entitlement::Denied => return InputStatus::NotEntitled,
            Entitlement::Unknown => return InputStatus::AccessUnknown,
            Entitlement::Granted => {}
        }
        if self.require_realtime && cap.freshness != Freshness::Realtime {
            return InputStatus::DelayNotAllowed;
        }
        if !compatible_checkpoint {
            if self.history.is_some_and(|required| {
                !cap.available_range
                    .is_some_and(|range| range.contains(required))
            }) {
                return InputStatus::Missing;
            }
            if verified_bars < self.warmup_bars {
                return InputStatus::WarmingUp;
            }
        }
        InputStatus::Ready
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamScope {
    pub connection: Label,
    pub stream: Label,
    pub epoch: u64,
    pub mapping_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub scope: StreamScope,
    pub native_id: Label,
    /// Only populated when provider ordering is documented for this scope.
    pub native_revision: Option<u64>,
    pub observed_at: i64,
    /// The provider's bar-start timestamp, expressed in UTC Unix seconds.
    pub source_time: Option<i64>,
    /// Provider-reported end, not the canonical slot end or a finality signal.
    pub source_end: Option<i64>,
    pub freshness: Freshness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finality {
    Provisional,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalityPolicy {
    /// No finality is inferred from a snapshot flag or an endpoint's end column.
    Unconfirmed,
    /// Explicit wall-clock policy over independently supplied calendar slots.
    CalendarElapsed { settlement_grace_seconds: u32 },
}

impl FinalityPolicy {
    pub fn classify(self, slot: TimeRange, observed_at: i64, delivery: Freshness) -> Finality {
        if self
            .eligible_at(slot, delivery)
            .is_some_and(|at| at <= observed_at)
        {
            Finality::Final
        } else {
            Finality::Provisional
        }
    }

    /// Earliest eligible time under this policy, independent of candle receipts.
    pub fn eligible_at(self, slot: TimeRange, delivery: Freshness) -> Option<i64> {
        let delay = match delivery {
            Freshness::Delayed { seconds } => seconds,
            Freshness::Unknown => return None,
            Freshness::Realtime | Freshness::Historical => 0,
        };
        match self {
            Self::CalendarElapsed {
                settlement_grace_seconds,
            } => slot
                .end()
                .checked_add(i64::from(settlement_grace_seconds.max(delay))),
            Self::Unconfirmed => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ohlcv {
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
}

impl Ohlcv {
    pub fn valid(self) -> bool {
        self.low <= self.open
            && self.open <= self.high
            && self.low <= self.close
            && self.close <= self.high
            && self.volume >= Decimal::ZERO
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candle {
    pub slot: TimeRange,
    pub values: Ohlcv,
    pub finality: Finality,
    pub provenance: Provenance,
}

impl Candle {
    pub(crate) fn same_delivery(&self, other: &Self) -> bool {
        self.slot == other.slot
            && self.values == other.values
            && self.finality == other.finality
            && self.provenance.scope == other.provenance.scope
            && self.provenance.native_id == other.provenance.native_id
            && self.provenance.native_revision == other.provenance.native_revision
            && self.provenance.source_time == other.provenance.source_time
            && self.provenance.source_end == other.provenance.source_end
            && self.provenance.freshness == other.provenance.freshness
    }
}

/// Evidence concerns pagination only, not market coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminator {
    VerifiedCursor,
    EmptyOffsetProbe,
    UnpaginatedResponse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageEnd {
    Next(Label),
    End(Terminator),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPage {
    pub series: SeriesId,
    pub scope: StreamScope,
    pub requested: TimeRange,
    pub cursor: Option<Label>,
    pub end: PageEnd,
    pub candles: Vec<Candle>,
}

pub trait Subscription: Send {
    fn next_candle(&mut self) -> Result<Option<Candle>, ProviderError>;
}

/// Market data only. Adapters may implement a subset; no polling-as-push.
pub trait MarketDataProvider: Send + Sync {
    fn definition(&self) -> &ProviderDefinition;
    fn connection(&self) -> &Connection;
    fn describe_capabilities(&self, series: &SeriesId, at: i64) -> CapabilitySnapshot;
    fn resolve_instrument(
        &self,
        symbol: &Label,
        at: i64,
    ) -> Result<ProviderSymbolMapping, ProviderError>;
    fn get_history(
        &self,
        request: &HistoryRequest,
        cursor: Option<&Label>,
    ) -> Result<HistoryPage, ProviderError>;
    fn get_snapshot(&self, _series: &SeriesId) -> Result<Candle, ProviderError> {
        Err(ProviderError::Unsupported(Operation::Snapshot))
    }
    fn open_subscription(
        &self,
        _series: &SeriesId,
    ) -> Result<Box<dyn Subscription>, ProviderError> {
        Err(ProviderError::Unsupported(Operation::Push))
    }
    fn health(&self) -> Health;
}

#[derive(Default)]
pub struct ProviderRegistry(BTreeMap<(Label, Label), Box<dyn MarketDataProvider>>);

impl ProviderRegistry {
    pub fn register(&mut self, provider: Box<dyn MarketDataProvider>) -> Result<(), ProviderError> {
        use std::collections::btree_map::Entry;
        match self.0.entry((
            provider.definition().id.clone(),
            provider.connection().id.clone(),
        )) {
            Entry::Occupied(_) => Err(ProviderError::InvalidRequest(
                "duplicate provider connection".into(),
            )),
            Entry::Vacant(slot) => {
                slot.insert(provider);
                Ok(())
            }
        }
    }
    pub fn get(&self, provider: &Label, connection: &Label) -> Option<&dyn MarketDataProvider> {
        self.0
            .get(&(provider.clone(), connection.clone()))
            .map(Box::as_ref)
    }
}

/// The host implements TLS, timeouts, shared quotas and credential resolution.
/// The request deliberately carries only a relative path and a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest {
    pub path_and_query: String,
    pub connection: Connection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadResponse {
    pub status: u16,
    pub retry_after_seconds: Option<u64>,
    pub received_at: i64,
    pub body: String,
}

impl ReadResponse {
    pub fn require_success(&self) -> Result<(), ProviderError> {
        match self.status {
            200 => Ok(()),
            401 => Err(ProviderError::AuthRequired),
            403 => Err(ProviderError::NotEntitled),
            404 => Err(ProviderError::NotFound),
            429 => Err(ProviderError::Quota {
                retry_after_seconds: self.retry_after_seconds,
            }),
            500..=599 => Err(ProviderError::Unavailable),
            status => Err(ProviderError::InvalidResponse(format!(
                "unexpected HTTP {status}"
            ))),
        }
    }
}

pub trait ReadTransport: Send + Sync {
    fn get(&self, request: &ReadRequest) -> Result<ReadResponse, ProviderError>;
}

/// Shared configured mapping/access boundary for read-only history adapters.
#[derive(Debug, Clone)]
pub struct HistoryListing<N> {
    pub mapping: ProviderSymbolMapping,
    pub shape: SeriesShape,
    pub capability: Capability,
    pub native: N,
}

pub struct HistoryProfiles<N> {
    pub definition: ProviderDefinition,
    pub connection: Connection,
    listings: Vec<HistoryListing<N>>,
    observed: Mutex<HistoryObservations>,
}

struct HistoryObservations {
    health: Health,
    /// Connection-level evidence; transient failures cannot clear a 401.
    authentication_required: bool,
    entitlements: BTreeMap<String, Entitlement>,
}

impl<N> HistoryProfiles<N> {
    pub fn new(
        definition: ProviderDefinition,
        connection: Connection,
        listings: Vec<HistoryListing<N>>,
    ) -> Result<Self, ProviderError> {
        if listings.iter().any(|l| {
            l.mapping.provider != definition.id
                || l.mapping.instrument != l.shape.instrument
                || !l.shape.is_explicit()
                || l.shape.channel != Channel::Candles
                || l.capability.operation != Operation::History
                || l.capability.freshness == Freshness::Realtime
        }) {
            return Err(ProviderError::InvalidRequest(
                "invalid history listing/profile".into(),
            ));
        }
        Ok(Self {
            definition,
            connection,
            listings,
            observed: Mutex::new(HistoryObservations {
                health: Health::Unverified,
                authentication_required: false,
                entitlements: BTreeMap::new(),
            }),
        })
    }

    pub fn listing(&self, request: &HistoryRequest) -> Result<&HistoryListing<N>, ProviderError> {
        if request.scope().connection != self.connection.id || !self.is_source(request.series()) {
            return Err(ProviderError::InvalidRequest(
                "wrong connection/source".into(),
            ));
        }
        let mut candidates = self.listings.iter().filter(|l| {
            l.shape == request.series().shape
                && l.mapping.version == request.scope().mapping_version
                && l.mapping.valid.contains(request.range())
        });
        let listing = candidates.next().ok_or(ProviderError::NotFound)?;
        let other: Vec<_> = candidates.map(|l| l.mapping.clone()).collect();
        if !other.is_empty() {
            return Err(ProviderError::Ambiguous(
                std::iter::once(listing.mapping.clone())
                    .chain(other)
                    .collect(),
            ));
        }
        match listing.capability.entitlement {
            Entitlement::AuthRequired => Err(ProviderError::AuthRequired),
            Entitlement::Denied => Err(ProviderError::NotEntitled),
            Entitlement::Granted | Entitlement::Unknown => Ok(listing),
        }
    }

    pub fn is_source(&self, series: &SeriesId) -> bool {
        matches!(&series.source, SeriesSource::Provider(id) if *id == self.definition.id)
    }

    pub fn resolve(&self, symbol: &Label, at: i64) -> Result<ProviderSymbolMapping, ProviderError> {
        let mut candidates = Vec::new();
        for l in self
            .listings
            .iter()
            .filter(|l| l.mapping.symbol == *symbol && l.mapping.valid.contains_time(at))
        {
            if !candidates.contains(&l.mapping) {
                candidates.push(l.mapping.clone());
            }
        }
        match candidates.as_slice() {
            [] => Err(ProviderError::NotFound),
            [only] => Ok(only.clone()),
            _ => Err(ProviderError::Ambiguous(candidates)),
        }
    }

    pub fn describe(
        &self,
        series: &SeriesId,
        at: i64,
        cap_range: impl Fn(&HistoryListing<N>, i64) -> Option<TimeRange>,
    ) -> CapabilitySnapshot {
        let mut snapshot = CapabilitySnapshot {
            series: series.clone(),
            connection: self.connection.id.clone(),
            checked_at: at,
            capabilities: Vec::new(),
        };
        if self.is_source(series) {
            let mut matching = self
                .listings
                .iter()
                .filter(|l| l.shape == series.shape && l.mapping.valid.contains_time(at));
            if let Some(listing) = matching.next().filter(|_| matching.next().is_none()) {
                let mut cap = listing.capability.clone();
                cap.available_range = cap_range(listing, at);
                let observed = self.observed.lock().expect("history profile lock");
                if observed.authentication_required {
                    cap.entitlement = Entitlement::AuthRequired;
                } else if let Some(entitlement) = observed.entitlements.get(&series.key()) {
                    cap.entitlement = *entitlement;
                }
                snapshot.capabilities.push(cap);
            }
        }
        snapshot
    }

    pub fn observe(&self, series: &SeriesId, result: &Result<HistoryPage, ProviderError>) {
        if !self.is_source(series) {
            return;
        }
        let mut observed = self.observed.lock().expect("history profile lock");
        observed.health = match result {
            Ok(_) => {
                observed.authentication_required = false;
                observed
                    .entitlements
                    .insert(series.key(), Entitlement::Granted);
                Health::Available
            }
            Err(ProviderError::AuthRequired) => {
                observed.authentication_required = true;
                Health::AuthRequired
            }
            Err(ProviderError::NotEntitled) => {
                observed
                    .entitlements
                    .insert(series.key(), Entitlement::Denied);
                Health::NotEntitled
            }
            Err(ProviderError::Quota {
                retry_after_seconds,
            }) => Health::RateLimited {
                retry_after_seconds: *retry_after_seconds,
            },
            Err(ProviderError::Unavailable | ProviderError::InvalidResponse(_)) => {
                Health::Unavailable
            }
            _ => return,
        };
    }

    pub fn health(&self) -> Health {
        self.observed.lock().expect("history profile lock").health
    }
}

pub fn url_component(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            write!(&mut out, "%{b:02X}").expect("writing to String cannot fail");
        }
    }
    out
}
