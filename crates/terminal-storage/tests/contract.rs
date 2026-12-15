use std::{
    fs,
    path::{Path, PathBuf},
    process,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, EventMetadata, Finality, HistoryCursor, HistoryRange, HistoryView,
    JournalEntry, JournalError, OutboxMessage, ProjectionKey, Record, RecoveryJournal,
};
use terminal_storage::{memory::MemoryJournal, SqliteJournal, MAX_PAGE_RECORDS, MAX_PAYLOAD_BYTES};

const SOURCE: &str = "MOEX/candles/d1/normalized-v1";

fn record(sequence: u64) -> Record {
    Record {
        sequence,
        timestamp: 100,
        revision: 0,
        payload: vec![1],
    }
}

fn event(
    sequence: u64,
    id: &str,
    revision: u32,
    available_at: Option<i64>,
    finality: Finality,
) -> JournalEntry {
    JournalEntry {
        record: Record {
            revision,
            ..record(sequence)
        },
        metadata: Some(EventMetadata {
            event_id: id.into(),
            event_type: "Candle".into(),
            schema_version: 1,
            normalization_version: 2,
            received_at: available_at.unwrap_or(200),
            available_at,
            source_sequence: None,
            causation_id: None,
            correlation_id: Some("subscription-A".into()),
            quality: "provider".into(),
            finality,
        }),
    }
}

fn key(namespace: &str, consumer_id: &str, config_generation: u64) -> ProjectionKey {
    ProjectionKey {
        namespace: namespace.into(),
        consumer_id: consumer_id.into(),
        config_generation,
        stream: SOURCE.into(),
    }
}

fn state(applied_cursor: u64, count: u8) -> Checkpoint {
    Checkpoint {
        applied_cursor,
        state: vec![count],
    }
}

fn message(id: &str, count: u8) -> OutboxMessage {
    OutboxMessage {
        id: id.into(),
        payload: vec![count],
    }
}

fn range(view: HistoryView) -> HistoryRange {
    HistoryRange {
        from: 100,
        to: 101,
        after: None,
        ingested_through: None,
        view,
    }
}

fn normal_contract(journal: &dyn RecoveryJournal) {
    let first = i64::MAX as u64;
    let forming = event(first, "day-A", 0, Some(101), Finality::Forming);
    let closed = event(first + 1, "day-A", 1, Some(102), Finality::Final);
    let corrected = event(first + 2, "day-A", 2, Some(104), Finality::Final);
    let unknown = event(first + 3, "day-B", 0, None, Finality::Final);
    let live = key("LIVE", "graph", 1);
    let alert = message("closed:day-A", 2);
    assert_eq!(journal.cursor(SOURCE).unwrap(), 0);
    journal
        .append_events(SOURCE, &[forming.clone(), closed.clone()])
        .unwrap();
    assert_eq!(
        journal.read(SOURCE, first, 1).unwrap().as_slice(),
        std::slice::from_ref(&closed.record)
    );
    journal
        .append(SOURCE, std::slice::from_ref(&closed.record))
        .unwrap();
    let barrier = journal.cursor(SOURCE).unwrap();
    assert_eq!(barrier, first + 1);
    assert_eq!(
        journal
            .commit(&live, 0, &state(barrier, 2), std::slice::from_ref(&alert))
            .unwrap(),
        ApplyOutcome::Committed
    );
    assert_eq!(
        journal
            .commit(
                &live,
                0,
                &state(barrier, 99),
                &[message("duplicate-effect", 99)]
            )
            .unwrap(),
        ApplyOutcome::AlreadyApplied
    );
    journal
        .append_events(
            SOURCE,
            &[closed.clone(), corrected.clone(), unknown.clone()],
        )
        .unwrap();
    assert_eq!(journal.cursor(SOURCE).unwrap(), first + 3);
    assert_eq!(
        journal.checkpoint(&live, None).unwrap(),
        Some(state(barrier, 2))
    );

    let mut buffer = Vec::with_capacity(2);
    let storage = buffer.as_ptr();
    journal
        .read_events_into(SOURCE, first, 2, &mut buffer)
        .unwrap();
    assert_eq!(buffer, [closed.clone(), corrected.clone()]);
    assert_eq!(buffer.as_ptr(), storage);
    journal
        .read_events_into(SOURCE, first, 0, &mut buffer)
        .unwrap();
    assert!(buffer.is_empty());
    journal
        .history_into(
            SOURCE,
            HistoryRange {
                ingested_through: Some(barrier),
                ..range(HistoryView::Corrected)
            },
            2,
            &mut buffer,
        )
        .unwrap();
    assert_eq!(buffer.as_slice(), std::slice::from_ref(&closed));
    journal
        .history_into(
            SOURCE,
            HistoryRange {
                after: Some(HistoryCursor {
                    timestamp: 100,
                    sequence: first + 1,
                }),
                ..range(HistoryView::AllRevisions)
            },
            2,
            &mut buffer,
        )
        .unwrap();
    assert_eq!(buffer, [corrected.clone(), unknown.clone()]);
    for (view, expected) in [
        (HistoryView::KnownAt(101), vec![forming]),
        (HistoryView::KnownAt(103), vec![closed]),
        (HistoryView::KnownAt(200), vec![corrected.clone()]),
        (HistoryView::Corrected, vec![corrected, unknown]),
    ] {
        journal
            .history_into(SOURCE, range(view), 2, &mut buffer)
            .unwrap();
        assert_eq!(buffer, expected);
    }
    assert_eq!(buffer.as_ptr(), storage);

    journal
        .commit(
            &live,
            barrier,
            &state(first + 3, 4),
            &[message("correction:day-A", 4)],
        )
        .unwrap();
    assert_eq!(
        journal.checkpoint(&live, Some(first + 2)).unwrap(),
        Some(state(barrier, 2))
    );
    for independent in [
        key("LIVE", "other", 1),
        key("LIVE", "graph", u64::MAX),
        key("REPLAY", "graph", 1),
    ] {
        assert_eq!(journal.checkpoint(&independent, None).unwrap(), None);
        assert_eq!(
            journal
                .commit(
                    &independent,
                    0,
                    &state(barrier, 2),
                    std::slice::from_ref(&alert)
                )
                .unwrap(),
            ApplyOutcome::Committed
        );
    }
    assert_eq!(
        journal.pending_outbox("LIVE", 1).unwrap().as_slice(),
        std::slice::from_ref(&alert)
    );
    journal.acknowledge_outbox("LIVE", &alert.id).unwrap();
    journal.acknowledge_outbox("LIVE", &alert.id).unwrap();
    assert_eq!(
        journal.pending_outbox("LIVE", 2).unwrap(),
        [message("correction:day-A", 4)]
    );
    journal
        .commit(
            &key("LIVE", "late-consumer", 1),
            0,
            &state(barrier, 2),
            std::slice::from_ref(&alert),
        )
        .unwrap();
    assert_eq!(
        journal.pending_outbox("LIVE", 2).unwrap(),
        [message("correction:day-A", 4)]
    );
    assert_eq!(journal.pending_outbox("REPLAY", 2).unwrap(), [alert]);
}

fn negative_contract(journal: &dyn RecoveryJournal) {
    let stream = "broken-input";
    assert!(matches!(
        journal.append(stream, &[record(0)]),
        Err(JournalError::InvalidInput(_))
    ));
    assert_eq!(
        journal.append(stream, &[record(7), record(9)]),
        Err(JournalError::SequenceGap {
            expected: 8,
            found: 9
        }),
    );
    assert_eq!(journal.cursor(stream).unwrap(), 0);
    journal.append(stream, &[record(7)]).unwrap();
    let changed = Record {
        revision: 1,
        ..record(7)
    };
    assert!(matches!(
        journal.append(stream, &[record(8), changed]),
        Err(JournalError::Conflict(_))
    ));
    assert_eq!(journal.cursor(stream).unwrap(), 7);
    assert!(matches!(
        journal.read(stream, 0, MAX_PAGE_RECORDS + 1),
        Err(JournalError::InvalidInput(_))
    ));
    let oversized = Record {
        payload: vec![0; MAX_PAYLOAD_BYTES + 1],
        ..record(8)
    };
    assert!(matches!(
        journal.append(stream, &[oversized]),
        Err(JournalError::InvalidInput(_))
    ));
    assert_eq!(journal.cursor(stream).unwrap(), 7);

    let stream = "broken-revisions";
    let closed = event(1, "bar", 1, Some(102), Finality::Final);
    let forming_again = event(2, "bar", 2, Some(103), Finality::Forming);
    assert!(matches!(
        journal.append_events(stream, &[closed.clone(), forming_again]),
        Err(JournalError::Conflict(_))
    ));
    assert_eq!(journal.cursor(stream).unwrap(), 0);
    journal
        .append_events(stream, std::slice::from_ref(&closed))
        .unwrap();
    let altered_id = event(1, "other", 1, Some(102), Finality::Final);
    assert!(matches!(
        journal.append_events(stream, &[altered_id]),
        Err(JournalError::Conflict(_))
    ));
    let reused_revision = event(2, "bar", 1, Some(103), Finality::Final);
    assert!(matches!(
        journal.append_events(stream, &[reused_revision]),
        Err(JournalError::Conflict(_))
    ));
    let mut future_received = event(2, "bar", 2, Some(103), Finality::Final);
    future_received.metadata.as_mut().unwrap().received_at = 110;
    assert!(matches!(
        journal.append_events(stream, &[future_received]),
        Err(JournalError::InvalidInput(_))
    ));
    let mut buffer = Vec::new();
    journal.read_events_into(stream, 0, 3, &mut buffer).unwrap();
    assert_eq!(buffer, [closed]);
    assert!(matches!(
        journal.history_into(
            stream,
            HistoryRange {
                from: 102,
                ..range(HistoryView::Corrected)
            },
            2,
            &mut buffer
        ),
        Err(JournalError::InvalidInput(_))
    ));

    let projection = ProjectionKey {
        stream: stream.into(),
        ..key("NEGATIVE", "graph", 1)
    };
    assert_eq!(
        journal.commit(&projection, 0, &state(2, 1), &[]),
        Err(JournalError::InputNotDurable { sequence: 2 })
    );
    let output = message("stable", 1);
    journal
        .commit(&projection, 0, &state(1, 1), std::slice::from_ref(&output))
        .unwrap();
    journal
        .append_events(stream, &[event(2, "bar", 2, Some(103), Finality::Final)])
        .unwrap();
    assert_eq!(
        journal.commit(&projection, 0, &state(2, 2), &[]),
        Err(JournalError::CursorConflict {
            expected: 0,
            actual: 1
        })
    );
    for group in [
        [message("new", 1), message("stable", 9)],
        [message("new", 1), message("new", 9)],
    ] {
        assert!(matches!(
            journal.commit(&projection, 1, &state(2, 2), &group),
            Err(JournalError::Conflict(_))
        ));
        assert_eq!(
            journal.checkpoint(&projection, None).unwrap(),
            Some(state(1, 1))
        );
        assert_eq!(
            journal.pending_outbox("NEGATIVE", 3).unwrap().as_slice(),
            std::slice::from_ref(&output)
        );
    }
    assert!(matches!(
        journal.acknowledge_outbox("REPLAY", &output.id),
        Err(JournalError::InvalidInput(_))
    ));
    assert_eq!(journal.pending_outbox("NEGATIVE", 3).unwrap(), [output]);
}

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let platform_temp = std::env::temp_dir();
        let approved_temp = platform_temp.join("opencode");
        let root = if approved_temp.is_dir() {
            approved_temp
        } else {
            platform_temp
        };
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = root.join(format!(
            "terminal-storage-contract-{}-{nonce}",
            process::id()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn memory_satisfies_port_contract() {
    let adapter = MemoryJournal::default();
    normal_contract(&adapter);
    negative_contract(&adapter);
}

#[test]
fn sqlite_satisfies_port_contract() {
    let dir = TestDir::new();
    let adapter = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    normal_contract(&adapter);
    negative_contract(&adapter);
}
