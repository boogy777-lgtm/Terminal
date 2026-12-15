//! Portable archive contracts. Archive I/O does not participate in the runtime commit.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const BUFFER_BYTES: usize = 65_536;
pub const MAX_SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_RECORDS: u32 = 100_000;
pub const MAX_SEGMENT_SPAN_MS: i64 = 366 * 24 * 60 * 60 * 1000;
pub const MAX_DOCUMENT_BYTES: u64 = 256 * 1024;
pub const MAX_PAGE_ENTRIES: usize = 512;
pub const MAX_MANIFEST_PAGES: usize = 128;
pub const MAX_BATCH_SEGMENTS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    ExportDenied,
    InvalidMetadata,
    InvalidProtocol,
    Limit,
    Integrity,
    Missing,
    Verifying,
    Busy,
    AuthRequired,
    WrongAccount,
    Forbidden,
    Locked,
    RateLimited,
    Quota,
    HrefExpired,
    Transient,
    Cancelled,
    Deadline,
    LocalIo,
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "archive: {self:?}")
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// One path component, also suitable for stable wire identifiers. No escaping is implicit.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Component(String);

impl Component {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 96
            || value.ends_with('.')
            || !value.as_bytes()[0].is_ascii_alphanumeric()
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(Error::InvalidMetadata);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Account is a provider-verified, client-bound namespace, not a local login hint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveId {
    pub account: Component,
    pub dataset: Component,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeriesIdentity {
    pub id: Component,
    pub venue: Component,
    pub board: Component,
    pub product: Component,
    pub provider: Component,
    pub route_epoch: u64,
    pub channel: Component,
    pub resolution: Component,
    pub price_basis: Component,
    pub adjustment: Component,
    pub units: Component,
    pub scale: u8,
    pub calendar_revision: Component,
    pub normalizer_revision: Component,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl Window {
    pub fn validate(self) -> Result<()> {
        if self.from_ms < self.to_ms {
            Ok(())
        } else {
            Err(Error::InvalidMetadata)
        }
    }

    pub fn contains(self, timestamp: i64) -> bool {
        self.from_ms <= timestamp && timestamp < self.to_ms
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.from_ms < other.to_ms && other.from_ms < self.to_ms
    }

    pub fn covers(self, other: Self) -> bool {
        self.from_ms <= other.from_ms && other.to_ms <= self.to_ms
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let window = Self {
            from_ms: self.from_ms.max(other.from_ms),
            to_ms: self.to_ms.min(other.to_ms),
        };
        (window.from_ms < window.to_ms).then_some(window)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportPermission {
    Granted,
    Denied,
    Unknown,
}

/// The application must resolve this against current policy for the full series identity.
pub trait ExportPolicy {
    fn cloud_export(&self, series: &SeriesIdentity) -> ExportPermission;
}

pub fn require_export(policy: &impl ExportPolicy, series: &SeriesIdentity) -> Result<()> {
    match policy.cloud_export(series) {
        ExportPermission::Granted => Ok(()),
        ExportPermission::Denied | ExportPermission::Unknown => Err(Error::ExportDenied),
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Digest(pub [u8; 32]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ObjectRef {
    pub hash: Digest,
    pub encoded_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ObjectKey {
    Segment(Digest),
    Index(Digest),
    Manifest { generation: u64, hash: Digest },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Put {
    Created,
    Pending,
    AlreadyExists,
}

#[derive(Clone, Copy)]
pub struct Budget<'a> {
    pub deadline: Instant,
    pub cancelled: &'a AtomicBool,
}

impl Budget<'_> {
    pub fn check(self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(Error::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Error::Deadline)
        } else {
            Ok(())
        }
    }
}

/// One connected account/dataset. Objects must be create-only; no remote deletes.
pub trait ArchiveStore {
    fn identity(&self) -> &ArchiveId;
    fn put(
        &mut self,
        key: ObjectKey,
        size: u64,
        input: &mut dyn Read,
        budget: Budget<'_>,
    ) -> Result<Put>;
    fn get(
        &mut self,
        key: ObjectKey,
        limit: u64,
        output: &mut dyn Write,
        budget: Budget<'_>,
    ) -> Result<u64>;
    fn size(&mut self, key: ObjectKey, budget: Budget<'_>) -> Result<u64>;
    /// One bounded catalogue page, newest generation first. Listing is a discovery hint only.
    fn manifests(&mut self, offset: u32, limit: u32, budget: Budget<'_>) -> Result<Vec<ObjectKey>>;
}

/// Fixed-point numeric history, UTC epoch milliseconds. `available_ms=None` means unknown.
/// The snapshot interface exposes neither arbitrary DB pages nor runtime state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryRow {
    pub event_ms: i64,
    pub received_ms: i64,
    pub available_ms: Option<i64>,
    pub scaled_value: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SegmentMeta {
    pub series: SeriesIdentity,
    pub range: Window,
    pub records: u32,
    pub finalised: bool,
    pub gaps: Vec<Window>,
    pub revision: u32,
    pub supersedes: Option<Digest>,
}

impl SegmentMeta {
    pub fn validate(&self) -> Result<()> {
        self.range.validate()?;
        if !(1..=MAX_RECORDS).contains(&self.records)
            || self.gaps.len() > MAX_PAGE_ENTRIES
            || self.series.scale > 18
            || (self.revision == 0) != self.supersedes.is_none()
            || self
                .range
                .to_ms
                .checked_sub(self.range.from_ms)
                .is_none_or(|span| span > MAX_SEGMENT_SPAN_MS)
        {
            return Err(Error::InvalidMetadata);
        }
        let mut previous_end = self.range.from_ms;
        for gap in &self.gaps {
            gap.validate()?;
            if gap.from_ms < previous_end || gap.to_ms > self.range.to_ms {
                return Err(Error::InvalidMetadata);
            }
            previous_end = gap.to_ms;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChannelRetention {
    #[default]
    Keep,
    EvictAfter(Duration),
}

/// Policy is supplied by the history owner. Unconfigured channels keep their data.
#[derive(Clone, Debug, Default)]
pub struct RetentionPolicy(BTreeMap<Component, ChannelRetention>);

impl RetentionPolicy {
    pub fn set(&mut self, channel: Component, retention: ChannelRetention) {
        self.0.insert(channel, retention);
    }

    /// Age is measured from the exclusive end of the finalised segment in UTC.
    pub fn permits_eviction(&self, meta: &SegmentMeta, now_ms: i64) -> bool {
        match self
            .0
            .get(&meta.series.channel)
            .copied()
            .unwrap_or_default()
        {
            ChannelRetention::Keep => false,
            ChannelRetention::EvictAfter(age) => {
                let elapsed = i128::from(now_ms) - i128::from(meta.range.to_ms);
                // Compare without rounding sub-millisecond policy durations down.
                meta.finalised && elapsed >= 0 && elapsed as u128 * 1_000_000 >= age.as_nanos()
            }
        }
    }
}

/// One raw input in a calculation record. A calculation with multiple inputs records
/// each reference; an output snapshot is not a substitute for any of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalculationInput {
    pub archive: ArchiveId,
    pub object: ObjectRef,
    pub segment: SegmentMeta,
    pub window: Window,
}

impl CalculationInput {
    pub fn validate(&self) -> Result<()> {
        self.segment.validate()?;
        self.window.validate()?;
        if !(1..=MAX_SEGMENT_BYTES).contains(&self.object.encoded_bytes)
            || self.segment.supersedes == Some(self.object.hash)
            || !self.segment.range.covers(self.window)
        {
            return Err(Error::InvalidMetadata);
        }
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum RawReplay {
    Exact(Vec<HistoryRow>),
    MissingRaw,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvictionOutcome {
    NotRetained,
    Kept,
    Pinned,
    Evicted,
}

/// Caller provides a consistent read snapshot restricted to the requested history rows.
/// Iterator ends only when that snapshot is complete; order is increasing `event_ms`.
pub trait HistorySnapshot {
    fn next_row(&mut self) -> Result<Option<HistoryRow>>;
}

/// Coverage and rows must be committed together, deduplicating by content hash.
/// This import is historical: no advancing live cursors or emitting live notifications.
pub trait HistoryImport {
    /// A namespaced sink may reject an archive before a restore reads any objects.
    fn check_archive(&self, _archive: &ArchiveId) -> Result<()> {
        Ok(())
    }

    fn import_verified(
        &mut self,
        object: ObjectRef,
        meta: &SegmentMeta,
        requested: Window,
        rows: &[HistoryRow],
    ) -> Result<()>;
}
