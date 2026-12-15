//! Portable persistence ports. Storage details and provider I/O stay outside the application.

use std::{error::Error, fmt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub sequence: u64,
    pub timestamp: i64,
    pub revision: u32,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalError {
    InvalidInput(&'static str),
    SequenceGap { expected: u64, found: u64 },
    Conflict(&'static str),
    CursorConflict { expected: u64, actual: u64 },
    InputNotDurable { sequence: u64 },
    QueueFull,
    StoreBusy,
    UnsupportedSchema(i64),
    WorkerUnavailable,
    Storage(String),
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) | Self::Conflict(message) => f.write_str(message),
            Self::SequenceGap { expected, found } => {
                write!(f, "expected input sequence {expected}, found {found}")
            }
            Self::CursorConflict { expected, actual } => {
                write!(f, "expected applied cursor {expected}, found {actual}")
            }
            Self::InputNotDurable { sequence } => {
                write!(f, "input sequence {sequence} is not durable")
            }
            Self::QueueFull => f.write_str("journal queue is full; no command was accepted"),
            Self::StoreBusy => f.write_str("journal store is locked by another owner"),
            Self::UnsupportedSchema(version) => write!(f, "unsupported journal schema {version}"),
            Self::WorkerUnavailable => f.write_str("journal worker is unavailable"),
            Self::Storage(message) => write!(f, "journal storage error: {message}"),
        }
    }
}

impl Error for JournalError {}

pub trait Journal: Send + Sync {
    /// Atomically append immutable records in one stream. The first sequence may be
    /// any positive value. New sequences thereafter must be contiguous. An exact
    /// duplicate succeeds, while different data at the same sequence conflicts.
    fn append(&self, stream: &str, records: &[Record]) -> Result<(), JournalError>;

    /// Read up to `limit` records in ascending sequence order, strictly after
    /// `after`. A short page need not be the last page; continue until empty.
    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>, JournalError>;

    /// Highest durable sequence, or zero if the stream has not received input.
    fn cursor(&self, stream: &str) -> Result<u64, JournalError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finality {
    NotApplicable,
    Forming,
    Final,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventMetadata {
    /// Stable source-scoped identity across revisions, not the ingest sequence.
    pub event_id: String,
    pub event_type: String,
    pub schema_version: u32,
    pub normalization_version: u32,
    pub received_at: i64,
    /// When the input actually became available; `None` represents unknown history.
    pub available_at: Option<i64>,
    pub source_sequence: Option<u64>,
    pub causation_id: Option<String>,
    pub correlation_id: Option<String>,
    pub quality: String,
    pub finality: Finality,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    pub record: Record,
    /// Legacy/facade records have no event envelope and cannot prove availability.
    pub metadata: Option<EventMetadata>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryView {
    /// All accepted versions, including entries without a known availability time.
    AllRevisions,
    /// Latest known revision of each event, regardless of availability time.
    Corrected,
    /// Latest revision that had become available by the supplied instant.
    KnownAt(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryCursor {
    pub timestamp: i64,
    pub sequence: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRange {
    pub from: i64,
    pub to: i64,
    pub after: Option<HistoryCursor>,
    /// Pin pages and revision selection to a captured durable cursor. `None`
    /// permits new input to become visible between pages.
    pub ingested_through: Option<u64>,
    pub view: HistoryView,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionKey {
    pub namespace: String,
    pub consumer_id: String,
    pub config_generation: u64,
    /// Full immutable stream identity, including source/route, partition and normalization lineage.
    pub stream: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub applied_cursor: u64,
    /// Application-owned versioned state and recovery data (coverage, snapshot, etc.).
    pub state: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxMessage {
    /// Stable effect ID within the namespace, including across consumer generations.
    pub id: String,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Committed,
    /// The range was already applied. State and notifications in the retry were ignored.
    AlreadyApplied,
}

pub trait RecoveryJournal: Journal {
    /// Append normalized input. Revisions use new ingest sequences; old entries
    /// remain immutable. An event ID keeps its event time and advances in revision
    /// order, and a final event cannot become forming again.
    fn append_events(&self, stream: &str, events: &[JournalEntry]) -> Result<(), JournalError>;

    /// Replace `out` with a page in ingest order, reusing its allocation.
    fn read_events_into(
        &self,
        stream: &str,
        after: u64,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError>;

    /// Replace `out` with a page ordered by `(timestamp, sequence)` in `[from, to)`.
    /// Continue with the last result as the exclusive cursor until a page is empty.
    /// Capture `Journal::cursor` as `range.ingested_through` for a stable view during ingestion.
    fn history_into(
        &self,
        stream: &str,
        range: HistoryRange,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError>;

    /// Restore the latest checkpoint, or the latest not after the supplied sequence.
    fn checkpoint(
        &self,
        key: &ProjectionKey,
        at_or_before: Option<u64>,
    ) -> Result<Option<Checkpoint>, JournalError>;

    /// Publish cumulative state for all input after `expected` through
    /// `checkpoint.applied_cursor`. The cursor must match and the new input must be
    /// durable. The new checkpoint and outbox are committed in the same transaction.
    fn commit(
        &self,
        key: &ProjectionKey,
        expected: u64,
        checkpoint: &Checkpoint,
        outbox: &[OutboxMessage],
    ) -> Result<ApplyOutcome, JournalError>;

    /// Read pending notifications in enqueue order. A lost acknowledgement permits
    /// redelivery with the same stable ID; the receiving sink must deduplicate by it.
    fn pending_outbox(
        &self,
        namespace: &str,
        limit: usize,
    ) -> Result<Vec<OutboxMessage>, JournalError>;

    /// Record successful delivery. Repeated acknowledgements of a known ID succeed.
    fn acknowledge_outbox(&self, namespace: &str, id: &str) -> Result<(), JournalError>;
}
