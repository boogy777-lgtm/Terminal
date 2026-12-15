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
    sync::mpsc::{self, SyncSender, TrySendError},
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

type Result<T> = std::result::Result<T, JournalError>;
type Job = Box<dyn FnOnce(&mut Connection) + Send>;

#[derive(Debug)]
pub struct SqliteJournal {
    queue: Option<SyncSender<Job>>,
    worker: Option<JoinHandle<()>>,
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
        };
        opened
            .recv()
            .map_err(|_| JournalError::WorkerUnavailable)??;
        Ok(journal)
    }

    fn run<T: Send + 'static>(
        &self,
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
        let stream = stream.to_owned();
        let mut buffer = mem::take(out);
        let (mut buffer, result) = self.run(move |connection| {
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
        validate_batch(records.len(), records.iter().map(|record| (record, None)))?;
        let entries = records
            .iter()
            .cloned()
            .map(|record| JournalEntry {
                record,
                metadata: None,
            })
            .collect::<Vec<_>>();
        let stream = stream.to_owned();
        self.run(move |connection| sqlite::append(connection, &stream, &entries))
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>> {
        let mut entries = Vec::new();
        self.read_events_into(stream, after, limit, &mut entries)?;
        Ok(entries.into_iter().map(|entry| entry.record).collect())
    }

    fn cursor(&self, stream: &str) -> Result<u64> {
        valid_key(stream)?;
        let stream = stream.to_owned();
        self.run(move |connection| sqlite::cursor(connection, &stream))
    }
}

impl RecoveryJournal for SqliteJournal {
    fn append_events(&self, stream: &str, events: &[JournalEntry]) -> Result<()> {
        valid_key(stream)?;
        validate_batch(
            events.len(),
            events
                .iter()
                .map(|entry| (&entry.record, entry.metadata.as_ref())),
        )?;
        let stream = stream.to_owned();
        let entries = events.to_vec();
        self.run(move |connection| sqlite::append(connection, &stream, &entries))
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
        let key = key.clone();
        self.run(move |connection| sqlite::checkpoint(connection, &key, at_or_before))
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
        let (key, checkpoint, outbox) = (key.clone(), checkpoint.clone(), outbox.to_vec());
        self.run(move |connection| sqlite::commit(connection, &key, expected, &checkpoint, &outbox))
    }

    fn pending_outbox(&self, namespace: &str, limit: usize) -> Result<Vec<OutboxMessage>> {
        valid_key(namespace)?;
        valid_count(limit, MAX_PAGE_RECORDS)?;
        let namespace = namespace.to_owned();
        self.run(move |connection| sqlite::pending_outbox(connection, &namespace, limit))
    }

    fn acknowledge_outbox(&self, namespace: &str, id: &str) -> Result<()> {
        valid_key(namespace)?;
        valid_key(id)?;
        let (namespace, id) = (namespace.to_owned(), id.to_owned());
        self.run(move |connection| sqlite::acknowledge_outbox(connection, &namespace, &id))
    }
}

fn valid_projection(key: &ProjectionKey) -> Result<()> {
    valid_key(&key.namespace)?;
    valid_key(&key.consumer_id)?;
    valid_key(&key.stream)
}

fn validate_batch<'a>(
    size: usize,
    rows: impl Iterator<Item = (&'a Record, Option<&'a EventMetadata>)>,
) -> Result<()> {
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
    Ok(())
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
