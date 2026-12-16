//! Offline synthetic adapter and optional SDK-backed quote replay, not a network client.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use terminal_data::coverage::GapKind;

pub mod reconnect;
#[cfg(feature = "vnquants")]
pub mod vnquants;

/// The optional SDK integration is for offline quote replay, not provider access.
pub const STATUS: &str = "EXPERIMENTAL/ACCESS_UNCONFIRMED";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Bounds,
    Invalid,
    Malformed,
    Stopped,
    Conflict,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub frame_bytes: usize,
    pub message_bytes: usize,
    pub batch: usize,
    pub slots: usize,
    pub label_bytes: usize,
    pub subscriptions: usize,
}

fn decode<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    frame_bytes: usize,
    limits: Limits,
) -> Result<T, Error> {
    if frame_bytes > limits.frame_bytes || bytes.len() > limits.message_bytes {
        return Err(Error::Bounds);
    }
    serde_json::from_slice::<terminal_input::Object<T>>(bytes)
        .map(|terminal_input::Object(record)| record)
        .map_err(|_| Error::Malformed)
}

/// Missing fields leave prior values unchanged; null and omission both mean no update.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quote {
    pub exchange_time: Option<i64>,
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub close: Option<f64>,
    pub volume: Option<f64>,
    pub change: Option<f64>,
}

// Shared by synthetic quotes, replayed quotes and recovery bars.
fn valid_ohlcv(
    open: Option<f64>,
    high: Option<f64>,
    low: Option<f64>,
    close: Option<f64>,
    volume: Option<f64>,
) -> bool {
    ![open, high, low, close]
        .into_iter()
        .flatten()
        .any(|value| !value.is_finite() || value <= 0.0)
        && !volume.is_some_and(|value| !value.is_finite() || value < 0.0)
        && !low.zip(high).is_some_and(|(low, high)| low > high)
        && [open, close].into_iter().flatten().all(|value| {
            !low.is_some_and(|low| value < low) && !high.is_some_and(|high| value > high)
        })
}

impl Quote {
    fn valid(&self) -> bool {
        valid_ohlcv(self.open, self.high, self.low, self.close, self.volume)
            && !self.change.is_some_and(|value| !value.is_finite())
    }

    pub fn apply_fragment(
        &mut self,
        bytes: &[u8],
        frame_bytes: usize,
        limits: Limits,
    ) -> Result<(), Error> {
        let update: Quote = decode(bytes, frame_bytes, limits)?;
        let mut next = self.clone();
        macro_rules! merge {
            ($($field:ident),+) => {$(
                if update.$field.is_some() {
                    next.$field = update.$field;
                }
            )+};
        }
        merge!(exchange_time, open, high, low, close, volume, change);
        if !next.valid() {
            return Err(Error::Invalid);
        }
        *self = next;
        Ok(())
    }
}

/// Half-open interval. Units are supplied consistently by the fixture caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Range {
    pub start: i64,
    pub end: i64,
}

impl Range {
    fn valid(self) -> bool {
        self.start < self.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finality {
    Unknown,
    Provisional,
    Final,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRow {
    pub slot: Range,
    pub finality: Finality,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryFragment {
    rows: Vec<HistoryRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Exhausted,
    Timeout,
    SocketClosed,
    Limit,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryResult {
    pub requested: Range,
    /// Finality declarations only, not verified OHLCV coverage.
    pub final_slots: Vec<Range>,
    pub gaps: Vec<(Range, GapKind)>,
    pub reason: StopReason,
    pub continuation: Option<String>,
    pub partial: bool,
}

/// Legacy metadata-only fixture: it cannot prove OHLCV coverage.
pub struct History {
    requested: Range,
    slots: Vec<Range>,
    rows: BTreeMap<Range, Finality>,
    deadline: u64,
    limits: Limits,
    stopped: Option<StopReason>,
}

impl History {
    pub fn new(
        requested: Range,
        slots: Vec<Range>,
        deadline: u64,
        limits: Limits,
    ) -> Result<Self, Error> {
        if slots.len() > limits.slots {
            return Err(Error::Bounds);
        }
        if !requested.valid()
            || slots
                .iter()
                .any(|r| !r.valid() || r.start < requested.start || r.end > requested.end)
            || slots.windows(2).any(|p| p[0].end > p[1].start)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            requested,
            slots,
            rows: BTreeMap::new(),
            deadline,
            limits,
            stopped: None,
        })
    }

    /// Time is a monotonic caller-supplied tick; heartbeats never move deadline.
    pub fn heartbeat(&mut self, now: u64) -> Result<(), Error> {
        if self.stopped.is_some() {
            return Err(Error::Stopped);
        }
        if now >= self.deadline {
            self.stopped = Some(StopReason::Timeout);
            return Err(Error::Stopped);
        }
        Ok(())
    }

    pub fn apply_fragment(
        &mut self,
        bytes: &[u8],
        frame_bytes: usize,
        now: u64,
    ) -> Result<(), Error> {
        self.heartbeat(now)?;
        let fragment: HistoryFragment = match decode(bytes, frame_bytes, self.limits) {
            Ok(fragment) => fragment,
            Err(Error::Bounds) => {
                self.stopped = Some(StopReason::Limit);
                return Err(Error::Bounds);
            }
            Err(err) => return Err(err),
        };
        if fragment.rows.len() > self.limits.batch {
            self.stopped = Some(StopReason::Limit);
            return Err(Error::Bounds);
        }
        let mut next = self.rows.clone();
        for row in fragment.rows {
            if self.slots.binary_search(&row.slot).is_err() {
                return Err(Error::Invalid);
            }
            match (next.get(&row.slot).copied(), row.finality) {
                (None, _)
                | (Some(Finality::Unknown), Finality::Unknown | Finality::Final)
                | (Some(Finality::Provisional), Finality::Provisional | Finality::Final)
                | (Some(Finality::Final), Finality::Final) => {
                    next.insert(row.slot, row.finality);
                }
                (Some(Finality::Unknown), Finality::Provisional)
                | (Some(Finality::Provisional), Finality::Unknown)
                | (Some(Finality::Final), Finality::Unknown | Finality::Provisional) => {
                    return Err(Error::Conflict);
                }
            }
        }
        self.rows = next;
        Ok(())
    }

    /// Even explicit exhaustion cannot establish OHLCV completeness here.
    pub fn finish(
        &mut self,
        reason: StopReason,
        continuation: Option<String>,
    ) -> Result<HistoryResult, Error> {
        if continuation
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > self.limits.label_bytes)
            || (reason == StopReason::Exhausted && continuation.is_some())
        {
            return Err(Error::Invalid);
        }
        let reason = *self.stopped.get_or_insert(reason);
        let mut covered = Vec::new();
        let mut gaps = Vec::new();
        for slot in &self.slots {
            match self.rows.get(slot).copied() {
                Some(Finality::Final) => covered.push(*slot),
                Some(Finality::Provisional) => gaps.push((*slot, GapKind::ProvisionalBar)),
                // GapKind has no unknown-finality variant; do not claim it was provisional.
                Some(Finality::Unknown) | None => gaps.push((*slot, GapKind::MissingBar)),
            }
        }
        Ok(HistoryResult {
            requested: self.requested,
            final_slots: covered,
            // Metadata alone cannot prove that any OHLCV field was present.
            partial: true,
            gaps,
            reason,
            continuation,
        })
    }
}

/// In-memory plan only: callers must actually re-establish and backfill.
pub struct Recovery {
    subscriptions: BTreeSet<String>,
    limits: Limits,
}

impl Recovery {
    pub fn new(limits: Limits) -> Self {
        Self {
            subscriptions: BTreeSet::new(),
            limits,
        }
    }

    pub fn subscribe(&mut self, subscription: &str) -> Result<(), Error> {
        if subscription.is_empty() || subscription.len() > self.limits.label_bytes {
            return Err(Error::Invalid);
        }
        if !self.subscriptions.contains(subscription)
            && self.subscriptions.len() >= self.limits.subscriptions
        {
            return Err(Error::Bounds);
        }
        self.subscriptions.insert(subscription.to_owned());
        Ok(())
    }

    pub fn plan(&self, history: &HistoryResult) -> RecoveryPlan {
        // Metadata-only finality never establishes OHLCV coverage.
        let mut backfill = history.final_slots.clone();
        backfill.extend(history.gaps.iter().map(|(range, _)| *range));
        backfill.sort_unstable();
        RecoveryPlan {
            subscriptions: self.subscriptions.iter().cloned().collect(),
            backfill,
            continuation: history.continuation.clone(),
            partial: history.partial,
            reason: history.reason,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RecoveryPlan {
    pub subscriptions: Vec<String>,
    pub backfill: Vec<Range>,
    pub continuation: Option<String>,
    pub partial: bool,
    pub reason: StopReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScannerQuality {
    Unverified,
    Indicative,
    Delayed,
}

/// External snapshot, intentionally not convertible to local bars or approval.
#[derive(Debug, Clone, PartialEq)]
pub struct ScannerSnapshot {
    source: String,
    source_version: String,
    instrument: String,
    observed_at: i64,
    unit: String,
    quality: ScannerQuality,
    value: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScannerFragment {
    source: String,
    source_version: String,
    instrument: String,
    observed_at: i64,
    unit: String,
    quality: ScannerQuality,
    value: f64,
}

impl ScannerSnapshot {
    pub fn from_fragment(bytes: &[u8], frame_bytes: usize, limits: Limits) -> Result<Self, Error> {
        let snapshot: ScannerFragment = decode(bytes, frame_bytes, limits)?;
        if [
            &snapshot.source,
            &snapshot.source_version,
            &snapshot.instrument,
            &snapshot.unit,
        ]
        .into_iter()
        .any(|s| s.trim().is_empty() || s.len() > limits.label_bytes)
            || !snapshot.value.is_finite()
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            source: snapshot.source,
            source_version: snapshot.source_version,
            instrument: snapshot.instrument,
            observed_at: snapshot.observed_at,
            unit: snapshot.unit,
            quality: snapshot.quality,
            value: snapshot.value,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn source_version(&self) -> &str {
        &self.source_version
    }

    pub fn instrument(&self) -> &str {
        &self.instrument
    }

    pub fn observed_at(&self) -> i64 {
        self.observed_at
    }

    pub fn unit(&self) -> &str {
        &self.unit
    }

    pub fn quality(&self) -> ScannerQuality {
        self.quality
    }

    pub fn value(&self) -> f64 {
        self.value
    }
}
