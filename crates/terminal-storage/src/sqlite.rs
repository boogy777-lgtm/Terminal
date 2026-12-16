use crate::{DIAGNOSTIC_BYTES, MAX_COMMAND_BYTES, MAX_PAYLOAD_BYTES};
use rusqlite::{
    params, Connection, ErrorCode, OpenFlags, OptionalExtension, Params, Row, Rows,
    TransactionBehavior,
};
use std::{fmt, fmt::Write, path::Path, time::Duration};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, EventMetadata, Finality, HistoryCursor, HistoryRange, HistoryView,
    JournalEntry, JournalError, OutboxMessage, ProjectionKey, Record,
};

const APPLICATION_ID: i32 = 0x544A_4E4C; // TJNL
const SCHEMA_VERSION: i64 = 1;
const SCHEMA: &str = "
CREATE TABLE journal_input (
    stream TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK (seq > -9223372036854775808),
    event_time INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    payload BLOB NOT NULL,
    event_id TEXT,
    event_type TEXT,
    schema_version INTEGER,
    normalization_version INTEGER,
    received_at INTEGER,
    available_at INTEGER,
    source_seq INTEGER,
    causation_id TEXT,
    correlation_id TEXT,
    quality TEXT,
    finality INTEGER,
    PRIMARY KEY (stream, seq),
    CHECK (event_id IS NULL OR (event_type IS NOT NULL AND schema_version IS NOT NULL
        AND normalization_version IS NOT NULL AND received_at IS NOT NULL
        AND quality IS NOT NULL AND finality IS NOT NULL AND finality BETWEEN 0 AND 2))
) STRICT, WITHOUT ROWID;
CREATE INDEX journal_by_time ON journal_input (stream, event_time, seq);
CREATE UNIQUE INDEX journal_by_revision ON journal_input (stream, event_id, revision)
    WHERE event_id IS NOT NULL;

CREATE TABLE journal_checkpoint (
    namespace TEXT NOT NULL,
    consumer TEXT NOT NULL,
    generation INTEGER NOT NULL,
    stream TEXT NOT NULL,
    applied_seq INTEGER NOT NULL,
    state BLOB NOT NULL,
    PRIMARY KEY (namespace, consumer, generation, stream, applied_seq),
    FOREIGN KEY (stream, applied_seq) REFERENCES journal_input (stream, seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE journal_outbox (
    ordinal INTEGER PRIMARY KEY,
    namespace TEXT NOT NULL,
    id TEXT NOT NULL,
    payload BLOB NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0 CHECK (delivered IN (0, 1)),
    UNIQUE (namespace, id)
) STRICT;
CREATE INDEX journal_pending_outbox ON journal_outbox (namespace) WHERE delivered = 0;
";

#[derive(Debug)]
pub(super) struct DbError(JournalError);

pub(super) type Result<T> = std::result::Result<T, DbError>;

impl From<JournalError> for DbError {
    fn from(error: JournalError) -> Self {
        Self(error)
    }
}

impl From<DbError> for JournalError {
    fn from(error: DbError) -> Self {
        error.0
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        Self(match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => JournalError::StoreBusy,
            _ => {
                let mut message = BoundedMessage(String::with_capacity(DIAGNOSTIC_BYTES));
                let _ = write!(message, "{error}");
                JournalError::Storage(message.0)
            }
        })
    }
}

struct BoundedMessage(String);

impl fmt::Write for BoundedMessage {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut end = text.len().min(DIAGNOSTIC_BYTES - self.0.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.0.push_str(&text[..end]);
        Ok(())
    }
}

pub(super) fn open(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(Duration::ZERO)?;
    // Set EXCLUSIVE before the first WAL access. SQLite then uses database-file
    // OS locks rather than the shared-memory WAL index and retains ownership.
    let locking: String =
        connection.pragma_update_and_check(None, "locking_mode", "EXCLUSIVE", |row| row.get(0))?;
    if !locking.eq_ignore_ascii_case("exclusive") {
        return Err(JournalError::Storage("exclusive locking is unavailable".into()).into());
    }
    connection.pragma_update(None, "foreign_keys", "ON")?;
    connection.pragma_update(None, "synchronous", "FULL")?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let id: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    match (id, version) {
        (APPLICATION_ID, SCHEMA_VERSION) => {}
        (APPLICATION_ID, _) => return Err(JournalError::UnsupportedSchema(version).into()),
        (0, 0)
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
                [],
                |row| row.get::<_, bool>(0),
            )? =>
        {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        _ => return Err(JournalError::Storage("not a terminal journal database".into()).into()),
    }
    tx.commit()?;
    let mode: String =
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(JournalError::Storage("WAL journal mode is unavailable".into()).into());
    }
    connection.pragma_update(None, "wal_autocheckpoint", 1_000)?;
    connection.pragma_update(None, "journal_size_limit", 16 * 1024 * 1024)?;
    Ok(connection)
}

// SQLite's INTEGER is signed. Flip the sign bit to keep the entire u64 domain
// in the same order, including for indexed range queries and cursor comparisons.
fn encode(value: u64) -> i64 {
    i64::from_ne_bytes(value.to_ne_bytes()) ^ i64::MIN
}

fn decode(value: i64) -> u64 {
    u64::from_ne_bytes((value ^ i64::MIN).to_ne_bytes())
}

pub(super) fn cursor(connection: &Connection, stream: &str) -> Result<u64> {
    Ok(connection
        .prepare_cached(
            "SELECT seq FROM journal_input WHERE stream = ?1 ORDER BY seq DESC LIMIT 1",
        )?
        .query_row([stream], |row| row.get(0))
        .optional()?
        .map_or(0, decode))
}

macro_rules! select_entries {
    ($($tail:literal),+) => {
        concat!(
            "SELECT e.seq, e.event_time, e.revision, e.payload, e.event_id, e.event_type,
                    e.schema_version, e.normalization_version, e.received_at, e.available_at,
                    e.source_seq, e.causation_id, e.correlation_id, e.quality, e.finality
             FROM journal_input AS e ",
            $($tail),+
        )
    };
}

fn finality_value(finality: Finality) -> i64 {
    match finality {
        Finality::NotApplicable => 0,
        Finality::Forming => 1,
        Finality::Final => 2,
    }
}

fn finality(value: i64) -> rusqlite::Result<Finality> {
    match value {
        0 => Ok(Finality::NotApplicable),
        1 => Ok(Finality::Forming),
        2 => Ok(Finality::Final),
        _ => Err(rusqlite::Error::IntegralValueOutOfRange(14, value)),
    }
}

fn entry(row: &Row<'_>) -> rusqlite::Result<JournalEntry> {
    let metadata = match row.get(4)? {
        Some(event_id) => Some(EventMetadata {
            event_id,
            event_type: row.get(5)?,
            schema_version: row.get(6)?,
            normalization_version: row.get(7)?,
            received_at: row.get(8)?,
            available_at: row.get(9)?,
            source_sequence: row.get::<_, Option<i64>>(10)?.map(decode),
            causation_id: row.get(11)?,
            correlation_id: row.get(12)?,
            quality: row.get(13)?,
            finality: finality(row.get(14)?)?,
        }),
        None => None,
    };
    Ok(JournalEntry {
        record: Record {
            sequence: decode(row.get(0)?),
            timestamp: row.get(1)?,
            revision: row.get(2)?,
            payload: row.get(3)?,
        },
        metadata,
    })
}

pub(super) fn append(
    connection: &mut Connection,
    stream: &str,
    events: &[JournalEntry],
) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let tx = connection.transaction()?;
    let mut last = cursor(&tx, stream)?;
    {
        let mut existing = tx.prepare_cached(select_entries!("WHERE stream = ?1 AND seq = ?2"))?;
        let mut revision = tx.prepare_cached(
            "SELECT event_time, revision, finality FROM journal_input WHERE stream = ?1
                AND event_id = ?2 ORDER BY revision DESC LIMIT 1",
        )?;
        let mut insert = tx.prepare_cached(
            "INSERT INTO journal_input (stream, seq, event_time, revision, payload,
                event_id, event_type, schema_version, normalization_version, received_at,
                available_at, source_seq, causation_id, correlation_id, quality, finality)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
        )?;
        for event in events {
            let record = &event.record;
            let seq = encode(record.sequence);
            if record.sequence <= last {
                if existing
                    .query_row(params![stream, seq], entry)
                    .optional()?
                    .is_some_and(|prior| {
                        prior.record == event.record
                            && (event.metadata.is_none() || prior.metadata == event.metadata)
                    })
                {
                    continue;
                }
                return Err(JournalError::Conflict(
                    "input sequence conflicts with immutable journal",
                )
                .into());
            }
            if last != 0 && record.sequence != last + 1 {
                return Err(JournalError::SequenceGap {
                    expected: last + 1,
                    found: record.sequence,
                }
                .into());
            }
            let meta = event.metadata.as_ref();
            if let Some(meta) = meta {
                let previous = revision
                    .query_row(params![stream, meta.event_id], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, u32>(1)?,
                            finality(row.get(2)?)?,
                        ))
                    })
                    .optional()?;
                if let Some((timestamp, prior, prior_finality)) = previous {
                    if record.timestamp != timestamp || record.revision <= prior {
                        return Err(JournalError::Conflict(
                            "event time changed or revision did not advance",
                        )
                        .into());
                    }
                    if !matches!(
                        (prior_finality, meta.finality),
                        (Finality::NotApplicable, Finality::NotApplicable)
                            | (Finality::Forming, Finality::Forming | Finality::Final)
                            | (Finality::Final, Finality::Final)
                    ) {
                        return Err(
                            JournalError::Conflict("invalid event finality transition").into()
                        );
                    }
                }
            }
            insert.execute(params![
                stream,
                seq,
                record.timestamp,
                record.revision,
                record.payload,
                meta.map(|e| &e.event_id),
                meta.map(|e| &e.event_type),
                meta.map(|e| e.schema_version),
                meta.map(|e| e.normalization_version),
                meta.map(|e| e.received_at),
                meta.and_then(|e| e.available_at),
                meta.and_then(|e| e.source_sequence).map(encode),
                meta.and_then(|e| e.causation_id.as_ref()),
                meta.and_then(|e| e.correlation_id.as_ref()),
                meta.map(|e| &e.quality),
                meta.map(|e| finality_value(e.finality)),
            ])?;
            last = record.sequence;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(super) enum Query {
    Ingest(u64),
    Time(HistoryRange),
}

pub(super) const BY_SEQUENCE: &str =
    select_entries!("WHERE e.stream = ?1 AND e.seq > ?2 ORDER BY e.seq LIMIT ?3");
// Use the clamped cursor as the only lower bound. A separate event_time bound
// makes SQLite seek by time alone and filter the cursor after the seek.
pub(super) const BY_TIME_ALL: &str = select_entries!(
    "WHERE e.stream = ?1 AND (e.event_time, e.seq) > (?2, ?3)
          AND e.event_time < ?4 AND e.seq <= ?5
     ORDER BY e.event_time, e.seq LIMIT ?6"
);
// The durable ceiling is not selective for a typical replay. Force the
// event/revision index rather than scanning earlier input within the stream.
pub(super) const BY_TIME_CORRECTED: &str = select_entries!(
    "WHERE e.stream = ?1 AND (e.event_time, e.seq) > (?2, ?3)
          AND e.event_time < ?4 AND e.seq <= ?5
          AND NOT EXISTS (SELECT 1 FROM journal_input AS newer INDEXED BY journal_by_revision
                          WHERE newer.stream = e.stream AND newer.event_id IS NOT NULL
                          AND newer.event_id = e.event_id AND newer.revision > e.revision
                          AND newer.seq <= ?5)
     ORDER BY e.event_time, e.seq LIMIT ?6"
);
pub(super) const BY_TIME_KNOWN: &str = select_entries!(
    "WHERE e.stream = ?1 AND (e.event_time, e.seq) > (?2, ?3)
          AND e.event_time < ?4 AND e.seq <= ?5 AND e.available_at <= ?7
          AND NOT EXISTS (SELECT 1 FROM journal_input AS newer INDEXED BY journal_by_revision
                          WHERE newer.stream = e.stream AND newer.event_id IS NOT NULL
                          AND newer.event_id = e.event_id AND newer.revision > e.revision
                          AND newer.seq <= ?5 AND newer.available_at <= ?7)
     ORDER BY e.event_time, e.seq LIMIT ?6"
);

pub(super) fn page(
    connection: &Connection,
    stream: &str,
    query: Query,
    limit: usize,
    out: &mut Vec<JournalEntry>,
) -> Result<()> {
    let limit = limit as i64;
    match query {
        Query::Ingest(after) => read(
            connection,
            BY_SEQUENCE,
            params![stream, encode(after), limit],
            out,
        ),
        Query::Time(range) => {
            // Sequence 0 is never stored, so encode(0) = i64::MIN includes
            // every record whose event time equals range.from.
            let floor = HistoryCursor {
                timestamp: range.from,
                sequence: 0,
            };
            let after = range
                .after
                .filter(|after| after.timestamp >= range.from)
                .unwrap_or(floor);
            let after_sequence = encode(after.sequence);
            let through = encode(range.ingested_through.unwrap_or(u64::MAX));
            let (sql, as_of) = match range.view {
                HistoryView::AllRevisions => (BY_TIME_ALL, None),
                HistoryView::Corrected => (BY_TIME_CORRECTED, None),
                HistoryView::KnownAt(time) => (BY_TIME_KNOWN, Some(time)),
            };
            let bindings: [&dyn rusqlite::ToSql; 7] = [
                &stream,
                &after.timestamp,
                &after_sequence,
                &range.to,
                &through,
                &limit,
                &as_of,
            ];
            let count = if as_of.is_some() { 7 } else { 6 };
            read(connection, sql, &bindings[..count], out)
        }
    }
}

fn read(
    connection: &Connection,
    sql: &str,
    args: impl Params,
    out: &mut Vec<JournalEntry>,
) -> Result<()> {
    collect_page(connection.prepare_cached(sql)?.query(args)?, out, entry)
}

fn collect_page<T>(
    mut rows: Rows<'_>,
    out: &mut Vec<T>,
    parse: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<()> {
    use rusqlite::types::ValueRef;
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        for column in 0..row.as_ref().column_count() {
            bytes += match row.get_ref(column)? {
                ValueRef::Blob(value) | ValueRef::Text(value) => value.len(),
                _ => 8,
            };
        }
        if bytes > MAX_COMMAND_BYTES {
            if out.is_empty() {
                return Err(JournalError::Storage("oversized journal row".into()).into());
            }
            break;
        }
        out.push(parse(row)?);
    }
    Ok(())
}

pub(super) fn checkpoint(
    connection: &Connection,
    key: &ProjectionKey,
    at_or_before: Option<u64>,
) -> Result<Option<Checkpoint>> {
    let mut statement = connection.prepare_cached(
        "SELECT applied_seq, state FROM journal_checkpoint
         WHERE namespace = ?1 AND consumer = ?2 AND generation = ?3 AND stream = ?4
             AND applied_seq <= ?5 ORDER BY applied_seq DESC LIMIT 1",
    )?;
    let mut rows = statement.query(params![
        key.namespace,
        key.consumer_id,
        encode(key.config_generation),
        key.stream,
        encode(at_or_before.unwrap_or(u64::MAX))
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if matches!(row.get_ref(1)?, rusqlite::types::ValueRef::Blob(state) if state.len() > MAX_PAYLOAD_BYTES)
    {
        return Err(JournalError::Storage("oversized checkpoint state".into()).into());
    }
    Ok(Some(Checkpoint {
        applied_cursor: decode(row.get(0)?),
        state: row.get(1)?,
    }))
}

pub(super) fn commit(
    connection: &mut Connection,
    key: &ProjectionKey,
    expected: u64,
    next: &Checkpoint,
    outbox: &[OutboxMessage],
) -> Result<ApplyOutcome> {
    let tx = connection.transaction()?;
    let actual = tx
        .prepare_cached(
            "SELECT applied_seq FROM journal_checkpoint
         WHERE namespace = ?1 AND consumer = ?2 AND generation = ?3 AND stream = ?4
         ORDER BY applied_seq DESC LIMIT 1",
        )?
        .query_row(
            params![
                key.namespace,
                key.consumer_id,
                encode(key.config_generation),
                key.stream
            ],
            |row| row.get(0),
        )
        .optional()?
        .map_or(0, decode);
    if next.applied_cursor <= actual {
        return Ok(ApplyOutcome::AlreadyApplied);
    }
    if expected != actual {
        return Err(JournalError::CursorConflict { expected, actual }.into());
    }
    let durable: bool = tx
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM journal_input WHERE stream = ?1 AND seq = ?2)",
        )?
        .query_row(params![key.stream, encode(next.applied_cursor)], |row| {
            row.get(0)
        })?;
    if !durable {
        return Err(JournalError::InputNotDurable {
            sequence: next.applied_cursor,
        }
        .into());
    }
    tx.prepare_cached(
        "INSERT INTO journal_checkpoint (namespace, consumer, generation, stream, applied_seq, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?.execute(params![key.namespace, key.consumer_id, encode(key.config_generation), key.stream,
                       encode(next.applied_cursor), next.state])?;
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO journal_outbox (namespace, id, payload) VALUES (?1, ?2, ?3)
             ON CONFLICT(namespace, id) DO NOTHING",
        )?;
        let mut existing = tx.prepare_cached(
            "SELECT payload = ?3 FROM journal_outbox WHERE namespace = ?1 AND id = ?2",
        )?;
        for item in outbox {
            let args = params![key.namespace, item.id, item.payload];
            if insert.execute(args)? == 0
                && !existing.query_row(args, |row| row.get::<_, bool>(0))?
            {
                return Err(
                    JournalError::Conflict("outbox ID reused with a different payload").into(),
                );
            }
        }
    }
    tx.commit()?;
    Ok(ApplyOutcome::Committed)
}

pub(super) fn pending_outbox(
    connection: &Connection,
    namespace: &str,
    limit: usize,
) -> Result<Vec<OutboxMessage>> {
    let mut statement = connection.prepare_cached(
        "SELECT id, payload FROM journal_outbox WHERE namespace = ?1 AND delivered = 0
         ORDER BY ordinal LIMIT ?2",
    )?;
    let mut out = Vec::with_capacity(limit);
    collect_page(
        statement.query(params![namespace, limit as i64])?,
        &mut out,
        |row| {
            Ok(OutboxMessage {
                id: row.get(0)?,
                payload: row.get(1)?,
            })
        },
    )?;
    Ok(out)
}

pub(super) fn acknowledge_outbox(connection: &Connection, namespace: &str, id: &str) -> Result<()> {
    if connection
        .prepare_cached("UPDATE journal_outbox SET delivered = 1 WHERE namespace = ?1 AND id = ?2")?
        .execute(params![namespace, id])?
        == 0
    {
        return Err(JournalError::InvalidInput("unknown outbox ID in namespace").into());
    }
    Ok(())
}
