use std::sync::atomic::{AtomicU8, Ordering};
use terminal_application::journal::{Journal, JournalError, Record};
use terminal_storage::memory::MemoryJournal;

// A rejected append models either no commit or a durable commit with a lost ACK.
pub(super) struct FailOne {
    journal: MemoryJournal,
    fault: AtomicU8,
}

impl FailOne {
    pub(super) fn new() -> Self {
        Self {
            journal: MemoryJournal::default(),
            fault: AtomicU8::new(0),
        }
    }

    pub(super) fn fail_next(&self, persisted: bool) {
        self.fault
            .store(if persisted { 2 } else { 1 }, Ordering::SeqCst);
    }
}

impl Journal for FailOne {
    fn append(&self, stream: &str, records: &[Record]) -> Result<(), JournalError> {
        match self.fault.swap(0, Ordering::SeqCst) {
            1 => Err(JournalError::WorkerUnavailable),
            2 => {
                self.journal.append(stream, records)?;
                Err(JournalError::WorkerUnavailable)
            }
            _ => self.journal.append(stream, records),
        }
    }

    fn read(&self, stream: &str, after: u64, limit: usize) -> Result<Vec<Record>, JournalError> {
        self.journal.read(stream, after, limit)
    }

    fn cursor(&self, stream: &str) -> Result<u64, JournalError> {
        self.journal.cursor(stream)
    }
}
