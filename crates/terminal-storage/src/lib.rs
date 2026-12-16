//! Local SQLite implementation of the application journal ports.
//!
//! SQL and the SQLite connection live on a dedicated worker. Calls are
//! synchronous at the port boundary; keep them off the UI/rendering thread.

pub mod memory;
mod sqlite;

use rusqlite::Connection;
use std::{
    mem,
    path::Path,
    sync::{
        mpsc::{self, SyncSender, TrySendError},
        Mutex,
    },
    thread::{self, JoinHandle},
};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, EventMetadata, HistoryRange, Journal, JournalEntry, JournalError,
    OutboxMessage, ProjectionKey, Record, RecoveryJournal,
};

/// Maximum number of commands waiting for the worker (in addition to the active one).
pub const QUEUE_CAPACITY: usize = 8;
pub const MAX_BATCH_RECORDS: usize = 4_096;
pub const MAX_PAGE_RECORDS: usize = 4_096;
pub const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
pub const MAX_COMMAND_BYTES: usize = 8 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 8192;
const TRANSPORT_BYTES: usize = 32 * 1024 * 1024;
const TRANSPORT_ITEMS: usize = QUEUE_CAPACITY + 1;
const DIAGNOSTIC_BYTES: usize = 1024;

type Result<T> = std::result::Result<T, JournalError>;
type Job = Box<dyn FnOnce(&mut Connection) + Send>;

// Counts copied keys/payloads, vector element capacity and bounded diagnostics,
// from admission through reply receipt. Fixed channel/job/allocator overhead,
// caller-owned buffers, SQLite internals and results after receipt are separate.
#[derive(Debug, Default)]
struct Usage {
    items: usize,
    bytes: usize,
}

struct Reservation<'a> {
    usage: &'a Mutex<Usage>,
    bytes: usize,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut usage = self.usage.lock().unwrap_or_else(|error| error.into_inner());
        usage.items -= 1;
        usage.bytes -= self.bytes;
    }
}

#[derive(Debug)]
pub struct SqliteJournal {
    queue: Option<SyncSender<Job>>,
    worker: Option<JoinHandle<()>>,
    usage: Mutex<Usage>,
}

impl SqliteJournal {
    /// Open a local database with exclusive ownership for the lifetime of this handle.
    /// SQLite holds OS locks; no application lock file survives a crashed owner.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        if path.as_os_str().is_empty() || path == Path::new(":memory:") {
            return Err(JournalError::InvalidInput("journal needs a database file"));
        }
        let (queue, jobs) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let (ready, opened) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("terminal-sqlite".into())
            .spawn(move || match sqlite::open(&path) {
                Ok(mut connection) => {
                    if ready.send(Ok(())).is_ok() {
                        for job in jobs {
                            job(&mut connection);
                        }
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|error| JournalError::Storage(error.to_string()))?;
        let journal = Self {
            queue: Some(queue),
            worker: Some(worker),
            usage: Mutex::new(Usage::default()),
        };
        opened
            .recv()
            .map_err(|_| JournalError::WorkerUnavailable)??;
        Ok(journal)
    }

    fn reserve(&self, bytes: usize) -> Result<Reservation<'_>> {
        let bytes = bytes
            .checked_add(DIAGNOSTIC_BYTES)
            .ok_or(JournalError::QueueFull)?;
        let mut usage = self.usage.lock().unwrap_or_else(|error| error.into_inner());
        let total = usage
            .bytes
            .checked_add(bytes)
            .ok_or(JournalError::QueueFull)?;
        if usage.items >= TRANSPORT_ITEMS || total > TRANSPORT_BYTES {
            return Err(JournalError::QueueFull);
        }
        usage.items += 1;
        usage.bytes = total;
        Ok(Reservation {
            usage: &self.usage,
            bytes,
        })
    }

    fn run<T: Send + 'static>(
        &self,
        _reservation: &Reservation<'_>,
        command: impl FnOnce(&mut Connection) -> sqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = mpsc::sync_channel(1);
        self.queue
            .as_ref()
            .ok_or(JournalError::WorkerUnavailable)?
            .try_send(Box::new(move |connection| {
                let _ = reply.send(command(connection));
            }))
            .map_err(|error| match error {
                TrySendError::Full(_) => JournalError::QueueFull,
                TrySendError::Disconnected(_) => JournalError::WorkerUnavailable,
            })?;
        Ok(result
            .recv()
            .map_err(|_| JournalError::WorkerUnavailable)??)
    }

    fn page(
        &self,
        stream: &str,
        query: sqlite::Query,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<()> {
        valid_key(stream)?;
        valid_count(limit, MAX_PAGE_RECORDS)?;
        out.clear();
        if limit == 0 {
            return Ok(());
        }
        let capacity = if out.capacity() <= MAX_PAGE_RECORDS {
            out.capacity().max(limit)
        } else {
            limit
        };
        let reservation = self.reserve(
            stream.len() + MAX_COMMAND_BYTES + capacity * mem::size_of::<JournalEntry>(),
        )?;
        let stream = stream.to_owned();
        let mut buffer = if out.capacity() <= MAX_PAGE_RECORDS {
            mem::take(out)
        } else {
            Vec::new()
        };
        if buffer.capacity() < limit {
            buffer.reserve_exact(limit);
        }
        let (mut buffer, result) = self.run(&reservation, move |connection| {
            let result = sqlite::page(connection, &stream, query, limit, &mut buffer);
            Ok((buffer, result))
        })?;
        if result.is_err() {
            buffer.clear();
        }
        *out = buffer;
        Ok(result?)
    }
}

impl Drop for SqliteJournal {
    fn drop(&mut self) {
        drop(self.queue.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Journal for SqliteJournal {
    fn append(&self, stream: &str, records: &[Record]) -> Result<()> {
        valid_key(stream)?;
        let bytes = validate_batch(records.len(), records.iter().map(|record| (record, None)))?;
        let reservation =
            self.reserve(stream.len() + bytes + records.len() * mem::size_of::<JournalEntry>())?;
        let entries = records
            .iter()
            .cloned()
            .map(|record| JournalEntry {
                record,
                metadata: None,
            })
            .collect::<Vec<_>>();
        let stream = stream.to_owned();
        self.run(&reservation, move |connection| {
            sqlite::append(connection, &stream, &entries)
        })
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>> {
        let mut entries = Vec::new();
        self.read_events_into(stream, after, limit, &mut entries)?;
        Ok(entries.into_iter().map(|entry| entry.record).collect())
    }

    fn cursor(&self, stream: &str) -> Result<u64> {
        valid_key(stream)?;
        let reservation = self.reserve(stream.len())?;
        let stream = stream.to_owned();
        self.run(&reservation, move |connection| {
            sqlite::cursor(connection, &stream)
        })
    }
}

impl RecoveryJournal for SqliteJournal {
    fn append_events(&self, stream: &str, events: &[JournalEntry]) -> Result<()> {
        valid_key(stream)?;
        let bytes = validate_batch(
            events.len(),
            events
                .iter()
                .map(|entry| (&entry.record, entry.metadata.as_ref())),
        )?;
        let reservation = self.reserve(stream.len() + bytes + mem::size_of_val(events))?;
        let stream = stream.to_owned();
        let entries = events.to_vec();
        self.run(&reservation, move |connection| {
            sqlite::append(connection, &stream, &entries)
        })
    }

    fn read_events_into(
        &self,
        stream: &str,
        after: u64,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<()> {
        self.page(stream, sqlite::Query::Ingest(after), limit, out)
    }

    fn history_into(
        &self,
        stream: &str,
        range: HistoryRange,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<()> {
        if range.from > range.to {
            return Err(JournalError::InvalidInput("reversed history range"));
        }
        self.page(stream, sqlite::Query::Time(range), limit, out)
    }

    fn checkpoint(
        &self,
        key: &ProjectionKey,
        at_or_before: Option<u64>,
    ) -> Result<Option<Checkpoint>> {
        valid_projection(key)?;
        let reservation = self.reserve(projection_bytes(key) + MAX_PAYLOAD_BYTES)?;
        let key = key.clone();
        self.run(&reservation, move |connection| {
            sqlite::checkpoint(connection, &key, at_or_before)
        })
    }

    fn commit(
        &self,
        key: &ProjectionKey,
        expected: u64,
        checkpoint: &Checkpoint,
        outbox: &[OutboxMessage],
    ) -> Result<ApplyOutcome> {
        valid_projection(key)?;
        if checkpoint.applied_cursor <= expected {
            return Err(JournalError::InvalidInput("checkpoint must advance cursor"));
        }
        valid_count(outbox.len(), MAX_BATCH_RECORDS)?;
        valid_payload(&checkpoint.state)?;
        let mut bytes = checkpoint.state.len();
        for item in outbox {
            valid_key(&item.id)?;
            valid_payload(&item.payload)?;
            bytes += item.id.len() + item.payload.len();
            valid_bytes(bytes)?;
        }
        let reservation = self.reserve(projection_bytes(key) + bytes + mem::size_of_val(outbox))?;
        let (key, checkpoint, outbox) = (key.clone(), checkpoint.clone(), outbox.to_vec());
        self.run(&reservation, move |connection| {
            sqlite::commit(connection, &key, expected, &checkpoint, &outbox)
        })
    }

    fn pending_outbox(&self, namespace: &str, limit: usize) -> Result<Vec<OutboxMessage>> {
        valid_key(namespace)?;
        valid_count(limit, MAX_PAGE_RECORDS)?;
        let reservation = self.reserve(
            namespace.len() + MAX_COMMAND_BYTES + limit * mem::size_of::<OutboxMessage>(),
        )?;
        let namespace = namespace.to_owned();
        self.run(&reservation, move |connection| {
            sqlite::pending_outbox(connection, &namespace, limit)
        })
    }

    fn acknowledge_outbox(&self, namespace: &str, id: &str) -> Result<()> {
        valid_key(namespace)?;
        valid_key(id)?;
        let reservation = self.reserve(namespace.len() + id.len())?;
        let (namespace, id) = (namespace.to_owned(), id.to_owned());
        self.run(&reservation, move |connection| {
            sqlite::acknowledge_outbox(connection, &namespace, &id)
        })
    }
}

fn projection_bytes(key: &ProjectionKey) -> usize {
    key.namespace.len() + key.consumer_id.len() + key.stream.len()
}

fn valid_projection(key: &ProjectionKey) -> Result<()> {
    valid_key(&key.namespace)?;
    valid_key(&key.consumer_id)?;
    valid_key(&key.stream)
}

fn validate_batch<'a>(
    size: usize,
    rows: impl Iterator<Item = (&'a Record, Option<&'a EventMetadata>)>,
) -> Result<usize> {
    valid_count(size, MAX_BATCH_RECORDS)?;
    let mut bytes = 0;
    for (record, metadata) in rows {
        if record.sequence == 0 {
            return Err(JournalError::InvalidInput(
                "input sequence must be positive",
            ));
        }
        valid_payload(&record.payload)?;
        bytes += 64 + record.payload.len();
        if let Some(metadata) = metadata {
            for value in [
                Some(&metadata.event_id),
                Some(&metadata.event_type),
                Some(&metadata.quality),
                metadata.causation_id.as_ref(),
                metadata.correlation_id.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                valid_key(value)?;
                bytes += value.len();
            }
            if metadata
                .available_at
                .is_some_and(|available| available < metadata.received_at)
            {
                return Err(JournalError::InvalidInput("event available before receipt"));
            }
        }
        valid_bytes(bytes)?;
    }
    Ok(bytes)
}

fn valid_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(JournalError::InvalidInput("empty or oversized journal key"));
    }
    Ok(())
}

fn valid_count(actual: usize, max: usize) -> Result<()> {
    if actual > max {
        return Err(JournalError::InvalidInput(
            "journal command exceeds row limit",
        ));
    }
    Ok(())
}

fn valid_payload(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(JournalError::InvalidInput(
            "journal payload exceeds byte limit",
        ));
    }
    Ok(())
}

fn valid_bytes(bytes: usize) -> Result<()> {
    if bytes > MAX_COMMAND_BYTES {
        return Err(JournalError::InvalidInput(
            "journal command exceeds byte limit",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
