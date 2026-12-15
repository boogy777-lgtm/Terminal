//! Process-local reference adapter for application tests and ephemeral runs.

use super::{
    valid_bytes, valid_count, valid_key, valid_payload, valid_projection, validate_batch, Result,
    MAX_BATCH_RECORDS, MAX_COMMAND_BYTES, MAX_PAGE_RECORDS,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::Bound::{Excluded, Unbounded},
    sync::{Arc, Mutex, MutexGuard},
};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, EventMetadata, Finality, HistoryRange, HistoryView, Journal,
    JournalEntry, JournalError, OutboxMessage, ProjectionKey, Record, RecoveryJournal,
};

/// Independent storage object with the journal's logical semantics, but no disk
/// durability or cross-process ownership. Clones share the same in-memory store.
#[derive(Clone, Default)]
pub struct MemoryJournal {
    store: Arc<Mutex<Store>>,
}

#[derive(Default)]
struct Store {
    streams: HashMap<String, Stream>,
    namespaces: HashMap<String, Namespace>,
}

#[derive(Default)]
struct Stream {
    input: BTreeMap<u64, JournalEntry>,
    times: BTreeSet<(i64, u64)>,
    revisions: HashMap<String, BTreeMap<u32, u64>>,
}

impl Stream {
    fn cursor(&self) -> u64 {
        self.input
            .last_key_value()
            .map_or(0, |(&sequence, _)| sequence)
    }

    fn insert(&mut self, entry: JournalEntry) {
        let sequence = entry.record.sequence;
        self.times.insert((entry.record.timestamp, sequence));
        if let Some(metadata) = &entry.metadata {
            self.revisions
                .entry(metadata.event_id.clone())
                .or_default()
                .insert(entry.record.revision, sequence);
        }
        self.input.insert(sequence, entry);
    }

    fn latest(&self, id: &str) -> Option<&JournalEntry> {
        let (_, sequence) = self.revisions.get(id)?.last_key_value()?;
        self.input.get(sequence)
    }

    fn visible(&self, entry: &JournalEntry, range: HistoryRange) -> bool {
        let ceiling = range.ingested_through.unwrap_or(u64::MAX);
        let eligible = |candidate: &JournalEntry| {
            candidate.record.sequence <= ceiling
                && match range.view {
                    HistoryView::KnownAt(as_of) => candidate
                        .metadata
                        .as_ref()
                        .and_then(|metadata| metadata.available_at)
                        .is_some_and(|available| available <= as_of),
                    _ => true,
                }
        };
        if !eligible(entry) {
            return false;
        }
        match (&entry.metadata, range.view) {
            (Some(metadata), HistoryView::Corrected | HistoryView::KnownAt(_)) => !self.revisions
                [&metadata.event_id]
                .range((Excluded(entry.record.revision), Unbounded))
                .any(|(_, sequence)| eligible(&self.input[sequence])),
            _ => true,
        }
    }
}

type Consumer = (String, u64, String);

fn consumer(key: &ProjectionKey) -> Consumer {
    (
        key.consumer_id.clone(),
        key.config_generation,
        key.stream.clone(),
    )
}

#[derive(Default)]
struct Namespace {
    projections: HashMap<Consumer, BTreeMap<u64, Checkpoint>>,
    outbox: Outbox,
}

#[derive(Default)]
struct Outbox {
    messages: Vec<OutboxMessage>,
    by_id: HashMap<String, usize>,
    pending: BTreeSet<usize>,
}

impl Outbox {
    fn enqueue(&mut self, message: &OutboxMessage) {
        let ordinal = self.messages.len();
        self.messages.push(message.clone());
        self.by_id.insert(message.id.clone(), ordinal);
        self.pending.insert(ordinal);
    }

    fn get(&self, id: &str) -> Option<&OutboxMessage> {
        self.by_id.get(id).map(|&ordinal| &self.messages[ordinal])
    }
}

impl MemoryJournal {
    fn lock(&self) -> Result<MutexGuard<'_, Store>> {
        self.store
            .lock()
            .map_err(|_| JournalError::Storage("memory journal state poisoned".into()))
    }

    fn append_validated(
        &self,
        stream: &str,
        events: impl Iterator<Item = JournalEntry>,
    ) -> Result<()> {
        let mut store = self.lock()?;
        let existing = store.streams.get(stream);
        let mut last = existing.map_or(0, Stream::cursor);
        let mut staged = BTreeMap::<u64, JournalEntry>::new();
        let mut staged_revisions = HashMap::<String, u64>::new();
        for event in events {
            let sequence = event.record.sequence;
            if sequence <= last {
                let accepted = staged
                    .get(&sequence)
                    .or_else(|| existing.and_then(|stream| stream.input.get(&sequence)));
                if accepted.is_some_and(|prior| {
                    prior.record == event.record
                        && (event.metadata.is_none() || prior.metadata == event.metadata)
                }) {
                    continue;
                }
                return Err(JournalError::Conflict(
                    "input sequence conflicts with immutable journal",
                ));
            }
            if last != 0 && sequence != last + 1 {
                return Err(JournalError::SequenceGap {
                    expected: last + 1,
                    found: sequence,
                });
            }
            if let Some(metadata) = &event.metadata {
                let previous = staged_revisions
                    .get(&metadata.event_id)
                    .and_then(|sequence| staged.get(sequence))
                    .or_else(|| existing.and_then(|stream| stream.latest(&metadata.event_id)));
                if let Some(prior) = previous {
                    validate_revision(prior, &event.record, metadata)?;
                }
                staged_revisions.insert(metadata.event_id.clone(), sequence);
            }
            staged.insert(sequence, event);
            last = sequence;
        }
        if !staged.is_empty() {
            let stream = store.streams.entry(stream.to_owned()).or_default();
            for entry in staged.into_values() {
                stream.insert(entry);
            }
        }
        Ok(())
    }
}

fn validate_revision(
    prior: &JournalEntry,
    record: &Record,
    metadata: &EventMetadata,
) -> Result<()> {
    if record.timestamp != prior.record.timestamp || record.revision <= prior.record.revision {
        return Err(JournalError::Conflict(
            "event time changed or revision did not advance",
        ));
    }
    let valid_finality = match metadata.finality {
        Finality::Final => [Finality::Forming, Finality::Final].as_slice(),
        Finality::Forming => [Finality::Forming].as_slice(),
        Finality::NotApplicable => [Finality::NotApplicable].as_slice(),
    };
    if !prior
        .metadata
        .as_ref()
        .is_some_and(|meta| valid_finality.contains(&meta.finality))
    {
        return Err(JournalError::Conflict("invalid event finality transition"));
    }
    Ok(())
}

impl Journal for MemoryJournal {
    fn append(&self, stream: &str, records: &[Record]) -> Result<()> {
        valid_key(stream)?;
        validate_batch(records.len(), records.iter().map(|record| (record, None)))?;
        self.append_validated(
            stream,
            records.iter().cloned().map(|record| JournalEntry {
                record,
                metadata: None,
            }),
        )
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>> {
        let mut out = Vec::new();
        self.read_events_into(stream, after, limit, &mut out)?;
        Ok(out.into_iter().map(|entry| entry.record).collect())
    }

    fn cursor(&self, stream: &str) -> Result<u64> {
        valid_key(stream)?;
        Ok(self.lock()?.streams.get(stream).map_or(0, Stream::cursor))
    }
}

impl RecoveryJournal for MemoryJournal {
    fn append_events(&self, stream: &str, events: &[JournalEntry]) -> Result<()> {
        valid_key(stream)?;
        validate_batch(
            events.len(),
            events
                .iter()
                .map(|entry| (&entry.record, entry.metadata.as_ref())),
        )?;
        self.append_validated(stream, events.iter().cloned())
    }

    fn read_events_into(
        &self,
        stream: &str,
        after: u64,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<()> {
        valid_key(stream)?;
        valid_count(limit, MAX_PAGE_RECORDS)?;
        out.clear();
        if let Some(stream) = self.lock()?.streams.get(stream) {
            let page = stream
                .input
                .range((Excluded(after), Unbounded))
                .map(|(_, entry)| entry);
            collect_page(page, limit, out, event_bytes);
        }
        Ok(())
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
        valid_key(stream)?;
        valid_count(limit, MAX_PAGE_RECORDS)?;
        out.clear();
        let after = range
            .after
            .filter(|cursor| cursor.timestamp >= range.from)
            .map_or((range.from, 0), |cursor| {
                (cursor.timestamp, cursor.sequence)
            });
        if after.0 < range.to {
            if let Some(stream) = self.lock()?.streams.get(stream) {
                let page = stream
                    .times
                    .range((Excluded(after), Excluded((range.to, 0))))
                    .map(|&(_, sequence)| &stream.input[&sequence])
                    .filter(|entry| stream.visible(entry, range));
                collect_page(page, limit, out, event_bytes);
            }
        }
        Ok(())
    }

    fn checkpoint(
        &self,
        key: &ProjectionKey,
        at_or_before: Option<u64>,
    ) -> Result<Option<Checkpoint>> {
        valid_projection(key)?;
        let store = self.lock()?;
        Ok(store
            .namespaces
            .get(&key.namespace)
            .and_then(|namespace| namespace.projections.get(&consumer(key)))
            .and_then(|history| {
                history
                    .range(..=at_or_before.unwrap_or(u64::MAX))
                    .next_back()
            })
            .map(|(_, checkpoint)| checkpoint.clone()))
    }

    fn commit(
        &self,
        key: &ProjectionKey,
        expected: u64,
        checkpoint: &Checkpoint,
        outbox: &[OutboxMessage],
    ) -> Result<ApplyOutcome> {
        valid_projection(key)?;
        let through = checkpoint.applied_cursor;
        if through <= expected {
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

        let mut store = self.lock()?;
        let consumer = consumer(key);
        let namespace = store.namespaces.get(&key.namespace);
        let actual = namespace
            .and_then(|namespace| namespace.projections.get(&consumer))
            .and_then(BTreeMap::last_key_value)
            .map_or(0, |(&sequence, _)| sequence);
        if through <= actual {
            return Ok(ApplyOutcome::AlreadyApplied);
        }
        if expected != actual {
            return Err(JournalError::CursorConflict { expected, actual });
        }
        if !store
            .streams
            .get(&key.stream)
            .is_some_and(|stream| stream.input.contains_key(&through))
        {
            return Err(JournalError::InputNotDurable { sequence: through });
        }

        let mut staged = HashMap::<&str, &OutboxMessage>::new();
        let mut enqueue = Vec::new();
        for item in outbox {
            let previous = staged
                .get(item.id.as_str())
                .copied()
                .or_else(|| namespace.and_then(|namespace| namespace.outbox.get(&item.id)));
            if let Some(previous) = previous {
                if previous.payload != item.payload {
                    return Err(JournalError::Conflict(
                        "outbox ID reused with a different payload",
                    ));
                }
            } else {
                staged.insert(&item.id, item);
                enqueue.push(item);
            }
        }
        let namespace = store.namespaces.entry(key.namespace.clone()).or_default();
        namespace
            .projections
            .entry(consumer)
            .or_default()
            .insert(through, checkpoint.clone());
        for item in enqueue {
            namespace.outbox.enqueue(item);
        }
        Ok(ApplyOutcome::Committed)
    }

    fn pending_outbox(&self, namespace: &str, limit: usize) -> Result<Vec<OutboxMessage>> {
        valid_key(namespace)?;
        valid_count(limit, MAX_PAGE_RECORDS)?;
        let mut out = Vec::new();
        if let Some(namespace) = self.lock()?.namespaces.get(namespace) {
            let outbox = &namespace.outbox;
            let messages = outbox
                .pending
                .iter()
                .map(|&ordinal| &outbox.messages[ordinal]);
            collect_page(messages, limit, &mut out, |item| {
                item.id.len() + item.payload.len()
            });
        }
        Ok(out)
    }

    fn acknowledge_outbox(&self, namespace: &str, id: &str) -> Result<()> {
        valid_key(namespace)?;
        valid_key(id)?;
        let mut store = self.lock()?;
        let outbox = store
            .namespaces
            .get_mut(namespace)
            .map(|namespace| &mut namespace.outbox);
        if let Some(outbox) = outbox {
            if let Some(ordinal) = outbox.by_id.get(id) {
                outbox.pending.remove(ordinal);
                return Ok(());
            }
        }
        Err(JournalError::InvalidInput("unknown outbox ID in namespace"))
    }
}

fn collect_page<'a, T: Clone + 'a>(
    entries: impl Iterator<Item = &'a T>,
    limit: usize,
    out: &mut Vec<T>,
    size: impl Fn(&T) -> usize,
) {
    let mut bytes = 0;
    for entry in entries.take(limit) {
        bytes += size(entry);
        if bytes > MAX_COMMAND_BYTES && !out.is_empty() {
            break;
        }
        out.push(entry.clone());
    }
}

fn event_bytes(entry: &JournalEntry) -> usize {
    // Include a fixed charge for the value/envelope as well as variable data.
    let envelope = entry.metadata.as_ref().map_or(0, |metadata| {
        metadata.event_id.len()
            + metadata.event_type.len()
            + metadata.quality.len()
            + metadata.causation_id.as_ref().map_or(0, String::len)
            + metadata.correlation_id.as_ref().map_or(0, String::len)
    });
    size_of::<JournalEntry>() + entry.record.payload.len() + envelope
}
