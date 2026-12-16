//! Fault-injected adapter around the real in-memory recovery journal.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, HistoryRange, Journal, JournalEntry, JournalError, OutboxMessage,
    ProjectionKey, Record, RecoveryJournal,
};
use terminal_storage::memory::MemoryJournal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Append,
    Commit,
    ReadEvents,
    Checkpoint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    QueueFull,
    Nack,
    LostAck,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    pub calls: usize,
    pub pages: Vec<(usize, usize)>,
}

#[derive(Clone, Default)]
pub struct PressureJournal {
    inner: MemoryJournal,
    fault: Arc<Mutex<Option<(Operation, Fault)>>>,
    stream: Arc<Mutex<Option<String>>>,
    key: Arc<Mutex<Option<ProjectionKey>>>,
    reads: Arc<Mutex<Reads>>,
    commits: Arc<AtomicUsize>,
}

impl From<MemoryJournal> for PressureJournal {
    fn from(inner: MemoryJournal) -> Self {
        Self {
            inner,
            ..Self::default()
        }
    }
}

impl PressureJournal {
    pub fn reject_next(&self, operation: Operation, fault: Fault) {
        assert!(self
            .fault
            .lock()
            .unwrap()
            .replace((operation, fault))
            .is_none());
    }

    fn inject<T>(
        &self,
        operation: Operation,
        call: impl FnOnce() -> Result<T, JournalError>,
    ) -> Result<T, JournalError> {
        let fault = {
            let mut slot = self.fault.lock().unwrap();
            if slot.as_ref().is_some_and(|(op, _)| *op == operation) {
                slot.take().map(|(_, fault)| fault)
            } else {
                None
            }
        };
        match fault {
            Some(Fault::QueueFull) => Err(JournalError::QueueFull),
            Some(Fault::Nack) => Err(JournalError::WorkerUnavailable),
            Some(Fault::LostAck) => {
                call()?;
                Err(JournalError::WorkerUnavailable)
            }
            None => call(),
        }
    }

    pub fn stream(&self) -> String {
        self.stream.lock().unwrap().clone().unwrap()
    }

    pub fn key(&self) -> ProjectionKey {
        self.key.lock().unwrap().clone().unwrap()
    }

    fn count_read(&self) {
        self.reads.lock().unwrap().calls += 1;
    }

    fn count_page(&self, limit: usize, len: usize) {
        let mut reads = self.reads.lock().unwrap();
        reads.calls += 1;
        reads.pages.push((limit, len));
    }

    pub fn take_reads(&self) -> Reads {
        std::mem::take(&mut *self.reads.lock().unwrap())
    }

    pub fn committed_count(&self) -> usize {
        self.commits.load(Ordering::SeqCst)
    }
}

impl Journal for PressureJournal {
    fn append(&self, stream: &str, records: &[Record]) -> Result<(), JournalError> {
        *self.stream.lock().unwrap() = Some(stream.to_owned());
        self.inject(Operation::Append, || self.inner.append(stream, records))
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>, JournalError> {
        self.count_read();
        self.inner.read(stream, after, limit)
    }

    fn cursor(&self, stream: &str) -> Result<u64, JournalError> {
        self.count_read();
        self.inner.cursor(stream)
    }
}

impl RecoveryJournal for PressureJournal {
    fn append_events(&self, stream: &str, events: &[JournalEntry]) -> Result<(), JournalError> {
        *self.stream.lock().unwrap() = Some(stream.to_owned());
        self.inject(Operation::Append, || {
            self.inner.append_events(stream, events)
        })
    }

    fn read_events_into(
        &self,
        stream: &str,
        after: u64,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError> {
        let result = self.inject(Operation::ReadEvents, || {
            self.inner.read_events_into(stream, after, limit, out)
        });
        self.count_page(limit, out.len());
        result
    }

    fn history_into(
        &self,
        stream: &str,
        range: HistoryRange,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError> {
        let result = self.inner.history_into(stream, range, limit, out);
        self.count_page(limit, out.len());
        result
    }

    fn checkpoint(
        &self,
        key: &ProjectionKey,
        at_or_before: Option<u64>,
    ) -> Result<Option<Checkpoint>, JournalError> {
        self.count_read();
        self.inject(Operation::Checkpoint, || {
            self.inner.checkpoint(key, at_or_before)
        })
    }

    fn commit(
        &self,
        key: &ProjectionKey,
        expected: u64,
        checkpoint: &Checkpoint,
        outbox: &[OutboxMessage],
    ) -> Result<ApplyOutcome, JournalError> {
        *self.key.lock().unwrap() = Some(key.clone());
        self.inject(Operation::Commit, || {
            let result = self.inner.commit(key, expected, checkpoint, outbox);
            if matches!(result, Ok(ApplyOutcome::Committed)) {
                self.commits.fetch_add(1, Ordering::SeqCst);
            }
            result
        })
    }

    fn pending_outbox(
        &self,
        namespace: &str,
        limit: usize,
    ) -> Result<Vec<OutboxMessage>, JournalError> {
        self.count_read();
        self.inner.pending_outbox(namespace, limit)
    }

    fn acknowledge_outbox(&self, namespace: &str, id: &str) -> Result<(), JournalError> {
        self.inner.acknowledge_outbox(namespace, id)
    }
}
