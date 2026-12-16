use super::*;
use rusqlite::params;
use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};
use terminal_application::journal::{Finality, HistoryCursor, HistoryView};

fn record(sequence: u64) -> Record {
    Record {
        sequence,
        timestamp: 100,
        revision: 0,
        payload: vec![42],
    }
}

fn event(
    sequence: u64,
    revision: u32,
    availability: Option<i64>,
    finality: Finality,
) -> JournalEntry {
    JournalEntry {
        record: Record {
            revision,
            payload: vec![revision as u8],
            ..record(sequence)
        },
        metadata: Some(EventMetadata {
            event_id: "bar-100".into(),
            event_type: "BarUpdated".into(),
            schema_version: 1,
            normalization_version: 1,
            received_at: availability.unwrap_or(200),
            available_at: availability,
            source_sequence: Some(u64::MAX),
            causation_id: None,
            correlation_id: Some("session-1".into()),
            quality: "provider".into(),
            finality,
        }),
    }
}

fn key(namespace: &str, consumer: &str, generation: u64) -> ProjectionKey {
    ProjectionKey {
        namespace: namespace.into(),
        consumer_id: consumer.into(),
        config_generation: generation,
        stream: "source".into(),
    }
}

fn checkpoint(applied_cursor: u64, value: u8) -> Checkpoint {
    Checkpoint {
        applied_cursor,
        state: vec![value],
    }
}

fn effect(id: &str, value: u8) -> OutboxMessage {
    OutboxMessage {
        id: id.into(),
        payload: vec![value],
    }
}

#[test]
fn append_is_atomic_contiguous_and_idempotent_in_full_unsigned_domain() {
    let path = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(path.path().join("journal.sqlite")).unwrap();
    let first = i64::MAX as u64;
    assert_eq!(db.cursor("a").unwrap(), 0);
    assert_eq!(
        db.append("a", &[record(first), record(first + 2)]),
        Err(JournalError::SequenceGap {
            expected: first + 1,
            found: first + 2
        })
    );
    assert_eq!(db.cursor("a").unwrap(), 0);
    db.append("a", &[record(first), record(first + 1)]).unwrap();
    db.append("a", &[record(first + 1), record(first + 2)])
        .unwrap();
    let changed = Record {
        payload: vec![9],
        ..record(first + 1)
    };
    assert!(matches!(
        db.append("a", &[record(first + 3), changed]),
        Err(JournalError::Conflict(_))
    ));
    assert!(matches!(
        db.append("a", &[record(first - 1)]),
        Err(JournalError::Conflict(_))
    ));
    assert_eq!(db.cursor("a").unwrap(), first + 2);
    db.append("other", &[record(u64::MAX)]).unwrap();
    db.append("other", &[record(u64::MAX)]).unwrap();
    assert_eq!(db.cursor("other").unwrap(), u64::MAX);
    assert!(db.read("other", u64::MAX, 10).unwrap().is_empty());
    assert!(matches!(
        db.append("other", &[record(0)]),
        Err(JournalError::InvalidInput(_))
    ));
    drop(db);
    let db = SqliteJournal::open(path.path().join("journal.sqlite")).unwrap();
    assert_eq!(db.read("a", first, 1).unwrap(), [record(first + 1)]);
    assert_eq!(
        db.read("a", first, 20).unwrap(),
        [record(first + 1), record(first + 2)]
    );
}

#[test]
fn event_revisions_keep_forming_final_and_point_in_time_history_distinct() {
    let path = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(path.path().join("journal.sqlite")).unwrap();
    let forming = event(11, 0, Some(101), Finality::Forming);
    let closed = event(12, 1, Some(120), Finality::Final);
    let corrected = event(13, 2, Some(200), Finality::Final);
    let unknown = event(14, 3, None, Finality::Final);
    let src = key("LIVE", "graph", 1);
    db.append_events("source", std::slice::from_ref(&forming))
        .unwrap();
    db.append("source", std::slice::from_ref(&forming.record))
        .unwrap();
    db.commit(&src, 0, &checkpoint(11, 0), &[]).unwrap();
    db.append_events("source", &[forming.clone(), closed.clone()])
        .unwrap();
    db.commit(&src, 11, &checkpoint(12, 1), &[]).unwrap();
    db.append_events(
        "source",
        &[closed.clone(), corrected.clone(), unknown.clone()],
    )
    .unwrap();
    let bad_revision = event(15, 2, Some(210), Finality::Final);
    let bad_lifecycle = event(15, 4, Some(210), Finality::Forming);
    assert!(matches!(
        db.append_events("source", &[bad_revision]),
        Err(JournalError::Conflict(_))
    ));
    assert!(matches!(
        db.append_events("source", &[bad_lifecycle]),
        Err(JournalError::Conflict(_))
    ));
    assert_eq!(db.cursor("source").unwrap(), 14);
    db.append_events("other-source", std::slice::from_ref(&forming))
        .unwrap();
    db.commit(&src, 12, &checkpoint(14, 3), &[]).unwrap();
    assert_eq!(
        db.checkpoint(&src, Some(13)).unwrap(),
        Some(checkpoint(12, 1))
    );
    assert_eq!(db.checkpoint(&src, Some(10)).unwrap(), None);
    let mut buffer = Vec::new();
    let mut history = HistoryRange {
        from: 100,
        to: 101,
        after: None,
        ingested_through: None,
        view: HistoryView::AllRevisions,
    };
    db.history_into("source", history, 2, &mut buffer).unwrap();
    assert_eq!(buffer, [forming.clone(), closed.clone()]);
    history.after = Some(HistoryCursor {
        timestamp: 100,
        sequence: 12,
    });
    db.history_into("source", history, 2, &mut buffer).unwrap();
    assert_eq!(buffer, [corrected.clone(), unknown.clone()]);
    history.after = None;
    history.ingested_through = Some(12);
    history.view = HistoryView::Corrected;
    db.history_into("source", history, 2, &mut buffer).unwrap();
    assert_eq!(buffer.as_slice(), std::slice::from_ref(&closed));
    history.ingested_through = None;
    for (view, expected) in [
        (HistoryView::KnownAt(100), vec![]),
        (HistoryView::KnownAt(119), vec![forming]),
        (HistoryView::KnownAt(199), vec![closed]),
        (HistoryView::KnownAt(i64::MAX), vec![corrected]),
        (HistoryView::Corrected, vec![unknown]),
    ] {
        history.view = view;
        db.history_into("source", history, 2, &mut buffer).unwrap();
        assert_eq!(buffer, expected);
    }
    history.from = 99;
    history.to = 100;
    db.history_into("source", history, 2, &mut buffer).unwrap();
    assert!(buffer.is_empty());
}

#[test]
fn history_cursor_clamps_to_from_and_resumes_ties_in_unsigned_order() {
    let path = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(path.path().join("journal.sqlite")).unwrap();
    // The tied rows encode to -1 and 0, on opposite sides of SQLite's sign boundary.
    let first = i64::MAX as u64;
    let entries = [
        (first - 1, 99, "before"),
        (first, 100, "first"),
        (first + 1, 100, "second"),
        (first + 2, 101, "end"),
    ]
    .map(|(sequence, timestamp, id)| {
        let mut entry = event(sequence, 0, Some(101), Finality::Final);
        entry.record.timestamp = timestamp;
        entry.metadata.as_mut().unwrap().event_id = id.into();
        entry
    });
    db.append_events("source", &entries).unwrap();
    let after = |timestamp, sequence| {
        Some(HistoryCursor {
            timestamp,
            sequence,
        })
    };
    let mut buffer = Vec::new();
    for view in [
        HistoryView::AllRevisions,
        HistoryView::Corrected,
        HistoryView::KnownAt(101),
    ] {
        for (cursor, expected) in [
            (None, &entries[1..2]),
            (after(99, 0), &entries[1..2]),
            (after(99, u64::MAX), &entries[1..2]),
            (after(100, first), &entries[2..3]),
            (after(100, first + 1), &[]),
        ] {
            let range = HistoryRange {
                from: 100,
                to: 101,
                after: cursor,
                ingested_through: None,
                view,
            };
            db.history_into("source", range, 1, &mut buffer).unwrap();
            assert_eq!(buffer, expected, "{view:?}, cursor {cursor:?}");
        }
    }
}

#[test]
fn applied_cursor_state_and_outbox_form_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    let consumer = key("LIVE", "one", 4);
    let output = effect("alert/one", 12);
    db.append("source", &[record(10), record(11), record(12)])
        .unwrap();
    for missing in [9, 13] {
        assert_eq!(
            db.commit(
                &consumer,
                0,
                &checkpoint(missing, 1),
                std::slice::from_ref(&output)
            ),
            Err(JournalError::InputNotDurable { sequence: missing }),
        );
    }
    assert_eq!(db.checkpoint(&consumer, None).unwrap(), None);
    assert!(db.pending_outbox("LIVE", 5).unwrap().is_empty());
    assert_eq!(
        db.commit(
            &consumer,
            0,
            &checkpoint(10, 4),
            std::slice::from_ref(&output)
        )
        .unwrap(),
        ApplyOutcome::Committed,
    );
    assert_eq!(
        db.commit(&consumer, 0, &checkpoint(10, 8), &[effect("spurious", 1)])
            .unwrap(),
        ApplyOutcome::AlreadyApplied,
    );
    assert_eq!(
        db.commit(&consumer, 0, &checkpoint(11, 9), &[]),
        Err(JournalError::CursorConflict {
            expected: 0,
            actual: 10
        }),
    );
    assert!(matches!(
        db.commit(
            &consumer,
            10,
            &checkpoint(11, 10),
            &[effect("must-roll-back", 2), effect("alert/one", 90)]
        ),
        Err(JournalError::Conflict(_))
    ));
    assert_eq!(
        db.checkpoint(&consumer, None).unwrap(),
        Some(checkpoint(10, 4))
    );
    assert_eq!(
        db.pending_outbox("LIVE", 5).unwrap().as_slice(),
        std::slice::from_ref(&output)
    );
    drop(db);
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    assert_eq!(db.cursor("source").unwrap(), 12);
    assert_eq!(
        db.checkpoint(&consumer, None).unwrap(),
        Some(checkpoint(10, 4))
    );
    // At-least-once delivery retries with the same stable ID after lost ack.
    let mut sink = HashSet::new();
    for _ in 0..2 {
        for item in db.pending_outbox("LIVE", 5).unwrap() {
            sink.insert(item.id);
        }
    }
    assert_eq!(sink.len(), 1);
    db.acknowledge_outbox("LIVE", &output.id).unwrap();
    db.acknowledge_outbox("LIVE", &output.id).unwrap();
    for independent in [
        key("LIVE", "two", 4),
        key("LIVE", "one", 5),
        key("REPLAY", "one", 4),
    ] {
        assert_eq!(
            db.commit(
                &independent,
                0,
                &checkpoint(12, 20),
                std::slice::from_ref(&output)
            )
            .unwrap(),
            ApplyOutcome::Committed
        );
        assert_eq!(
            db.checkpoint(&independent, None).unwrap(),
            Some(checkpoint(12, 20))
        );
    }
    assert!(db.pending_outbox("LIVE", 5).unwrap().is_empty());
    assert_eq!(db.pending_outbox("REPLAY", 5).unwrap(), [output]);
    drop(db);
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    assert!(db.pending_outbox("LIVE", 5).unwrap().is_empty());
}

#[test]
fn sequence_and_time_pages_use_expected_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    db.run(&db.reserve(0).unwrap(), |connection| {
        fn explain(
            connection: &Connection,
            sql: &str,
            params: impl rusqlite::Params,
        ) -> sqlite::Result<Vec<String>> {
            let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let rows = statement.query_map(params, |row| row.get::<_, String>(3))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        }
        let ingest = explain(connection, sqlite::BY_SEQUENCE, params!["s", 0_i64, 8])?;
        assert!(
            ingest
                .iter()
                .any(|line| line.contains("SEARCH e USING PRIMARY KEY")),
            "{ingest:?}"
        );
        for sql in [
            sqlite::BY_TIME_ALL,
            sqlite::BY_TIME_CORRECTED,
            sqlite::BY_TIME_KNOWN,
        ] {
            let plan = if sql == sqlite::BY_TIME_KNOWN {
                explain(
                    connection,
                    sql,
                    params!["s", 50_i64, -1_i64, 100_i64, i64::MAX, 8, 100_i64],
                )?
            } else {
                explain(
                    connection,
                    sql,
                    params!["s", 50_i64, -1_i64, 100_i64, i64::MAX, 8],
                )?
            };
            assert!(
                plan.iter()
                    .any(|line| line.contains("SEARCH e USING INDEX journal_by_time")
                        && line.contains("stream=?")
                        && line.contains("(event_time,seq)>(?,?)")),
                "expected a compound cursor seek, not just an indexed time scan: \
                 {plan:?}"
            );
            assert!(
                !plan.iter().any(|line| line.contains("TEMP B-TREE")),
                "{plan:?}"
            );
            if sql != sqlite::BY_TIME_ALL {
                assert!(
                    plan.iter().any(|line| line
                        .contains("SEARCH newer USING INDEX journal_by_revision")
                        || line.contains("SEARCH newer USING COVERING INDEX journal_by_revision")),
                    "{plan:?}"
                );
            }
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn backfill_is_page_bounded_at_one_ten_and_hundred_times_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    let mut buffer = Vec::with_capacity(16);
    let initial_buffer = buffer.as_ptr();
    for pages in [1_u64, 10, 100] {
        let stream = format!("source/{pages}");
        for page in 0..pages {
            let records: Vec<_> = (1..=16).map(|offset| record(page * 16 + offset)).collect();
            db.append(&stream, &records).unwrap();
        }
        let mut after = 0;
        let mut visited_pages = 0;
        loop {
            db.read_events_into(&stream, after, 16, &mut buffer)
                .unwrap();
            assert_eq!(buffer.as_ptr(), initial_buffer);
            if buffer.is_empty() {
                break;
            }
            assert_eq!(buffer.len(), 16);
            assert_eq!(buffer[0].record.sequence, after + 1);
            after = buffer.last().unwrap().record.sequence;
            visited_pages += 1;
        }
        assert_eq!(visited_pages, pages);
        assert_eq!(after, pages * 16);
    }
    assert!(matches!(
        db.read("source/100", 0, MAX_PAGE_RECORDS + 1),
        Err(JournalError::InvalidInput(_))
    ));
    let large: Vec<_> = (1..=5)
        .map(|sequence| Record {
            payload: vec![0; MAX_PAYLOAD_BYTES],
            ..record(sequence)
        })
        .collect();
    db.append("large", &large).unwrap();
    let next: Vec<_> = (6..=10)
        .map(|sequence| Record {
            payload: vec![0; MAX_PAYLOAD_BYTES],
            ..record(sequence)
        })
        .collect();
    db.append("large", &next).unwrap();
    let page = db.read("large", 0, 10).unwrap();
    assert!(!page.is_empty() && page.len() < 10);
    let rest = db.read("large", page.last().unwrap().sequence, 10).unwrap();
    assert_eq!(
        page.into_iter().chain(rest).collect::<Vec<_>>(),
        [large, next].concat()
    );
}

#[test]
fn journal_reuses_worker_and_connection_until_drop() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    let caller = thread::current().id();
    let worker = db
        .run(&db.reserve(0).unwrap(), |connection| {
            connection.execute_batch(
                "CREATE TEMP TABLE worker_probe (value INTEGER NOT NULL);
                 CREATE TEMP TRIGGER worker_probe_commit
                 AFTER INSERT ON main.journal_checkpoint
                 BEGIN
                     INSERT INTO worker_probe VALUES (NEW.applied_seq);
                 END;",
            )?;
            Ok(thread::current().id())
        })
        .unwrap();
    assert_ne!(worker, caller);

    let consumer = key("LIVE", "graph", 1);
    for sequence in 1..=3 {
        db.append("source", &[record(sequence)]).unwrap();
        db.commit(
            &consumer,
            sequence - 1,
            &checkpoint(sequence, sequence as u8),
            &[],
        )
        .unwrap();
        assert_eq!(
            db.read("source", 0, 10).unwrap(),
            (1..=sequence).map(record).collect::<Vec<_>>()
        );
        assert_eq!(
            db.checkpoint(&consumer, None).unwrap(),
            Some(checkpoint(sequence, sequence as u8))
        );
        let (current_worker, commits) = db
            .run(&db.reserve(0).unwrap(), |connection| {
                let commits =
                    connection.query_row("SELECT COUNT(*) FROM temp.worker_probe", [], |row| {
                        row.get::<_, u64>(0)
                    })?;
                Ok((thread::current().id(), commits))
            })
            .unwrap();
        assert_eq!(current_worker, worker);
        assert_eq!(commits, sequence);
    }

    drop(db);
    let reopened = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    assert_eq!(
        reopened.read("source", 0, 10).unwrap(),
        (1..=3).map(record).collect::<Vec<_>>()
    );
    assert_eq!(
        reopened.checkpoint(&consumer, None).unwrap(),
        Some(checkpoint(3, 3))
    );
    let (reopened_worker, temporary_objects) = reopened
        .run(&reopened.reserve(0).unwrap(), |connection| {
            let count = connection.query_row(
                "SELECT COUNT(*) FROM sqlite_temp_master \
                 WHERE name IN ('worker_probe', 'worker_probe_commit')",
                [],
                |row| row.get::<_, u64>(0),
            )?;
            Ok((thread::current().id(), count))
        })
        .unwrap();
    assert_ne!(reopened_worker, caller);
    assert_eq!(temporary_objects, 0);
}

#[test]
fn saturated_worker_queue_reports_backpressure_without_acquiring_an_extra_slot() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    let (release, block) = mpsc::sync_channel::<()>(0);
    let (started, wait) = mpsc::sync_channel::<()>(0);
    let queue = db.queue.as_ref().unwrap();
    assert!(queue
        .try_send(Box::new(move |_| {
            started.send(()).unwrap();
            let _ = block.recv();
        }))
        .is_ok());
    wait.recv().unwrap();
    for _ in 0..QUEUE_CAPACITY {
        assert!(queue.try_send(Box::new(|_| {})).is_ok());
    }
    let error = db.append("saturated", &[record(1)]).unwrap_err();
    drop(release);
    assert_eq!(error, JournalError::QueueFull);
    assert_eq!(db.usage.lock().unwrap().items, 0);
}

#[test]
fn admission_enforces_exact_bytes_items_and_releases_after_failure() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    assert!(matches!(
        db.reserve(usize::MAX),
        Err(JournalError::QueueFull)
    ));
    assert!(matches!(
        db.reserve(TRANSPORT_BYTES - DIAGNOSTIC_BYTES + 1),
        Err(JournalError::QueueFull)
    ));
    let full = db.reserve(TRANSPORT_BYTES - DIAGNOSTIC_BYTES).unwrap();
    assert!(matches!(db.reserve(0), Err(JournalError::QueueFull)));
    let mut oversized = Vec::with_capacity(MAX_PAGE_RECORDS + 1);
    let capacity = oversized.capacity();
    assert_eq!(
        db.read_events_into("s", 0, 1, &mut oversized),
        Err(JournalError::QueueFull)
    );
    assert_eq!(oversized.capacity(), capacity);
    drop(full);
    let reservations: Vec<_> = (0..TRANSPORT_ITEMS)
        .map(|_| db.reserve(0).unwrap())
        .collect();
    assert!(matches!(db.reserve(0), Err(JournalError::QueueFull)));
    drop(reservations);
    assert!(matches!(
        db.append("s", &[record(1), record(3)]),
        Err(JournalError::SequenceGap { .. })
    ));
    assert_eq!(db.usage.lock().unwrap().items, 0);
    db.append("s", &[record(1)]).unwrap();
}

#[test]
fn disconnected_worker_releases_reservation_and_diagnostics_are_bounded() {
    let (queue, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    drop(receiver);
    let db = SqliteJournal {
        queue: Some(queue),
        worker: None,
        usage: Mutex::new(Usage::default()),
    };
    assert_eq!(db.cursor("s"), Err(JournalError::WorkerUnavailable));
    assert_eq!(db.usage.lock().unwrap().items, 0);

    let error = sqlite::DbError::from(rusqlite::Error::InvalidColumnName("я".repeat(4096)));
    let JournalError::Storage(message) = JournalError::from(error) else {
        panic!("expected storage error");
    };
    assert!(message.len() <= DIAGNOSTIC_BYTES);
}

#[test]
fn sqlite_policy_and_wal_checkpoint_survive_reopen() {
    fn verify(db: &SqliteJournal, sequence: u64) {
        db.append("policy", &[record(sequence)]).unwrap();
        let (mode, synchronous, autocheckpoint, size_limit, locking, foreign_keys, wal) = db
            .run(&db.reserve(0).unwrap(), |connection| {
                let mode: String =
                    connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
                let synchronous: i64 =
                    connection.pragma_query_value(None, "synchronous", |row| row.get(0))?;
                let autocheckpoint: i64 =
                    connection.pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))?;
                let size_limit: i64 =
                    connection.pragma_query_value(None, "journal_size_limit", |row| row.get(0))?;
                let locking: String =
                    connection.pragma_query_value(None, "locking_mode", |row| row.get(0))?;
                let foreign_keys: i64 =
                    connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
                let wal: (i64, i64, i64) =
                    connection.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?;
                Ok((
                    mode,
                    synchronous,
                    autocheckpoint,
                    size_limit,
                    locking,
                    foreign_keys,
                    wal,
                ))
            })
            .unwrap();
        assert!(mode.eq_ignore_ascii_case("wal"));
        assert_eq!(synchronous, 2); // SQLite FULL
        assert_eq!(autocheckpoint, 1_000);
        assert_eq!(size_limit, 16 * 1024 * 1024);
        assert!(locking.eq_ignore_ascii_case("exclusive"));
        assert_eq!(foreign_keys, 1);
        eprintln!(
            "commit {sequence}: WAL checkpoint busy={}, frames={}, checkpointed={}",
            wal.0, wal.1, wal.2
        );
        assert_eq!(wal.0, 0);
        assert!(wal.1 >= 1);
        assert_eq!(wal.2, wal.1);
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.sqlite");
    let db = SqliteJournal::open(&path).unwrap();
    verify(&db, 1);
    drop(db);
    let db = SqliteJournal::open(&path).unwrap();
    verify(&db, 2);
}

#[test]
fn concurrent_page_reservations_exhaust_bytes_before_items_and_retry() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    let page_bytes = MAX_COMMAND_BYTES + MAX_PAGE_RECORDS * mem::size_of::<JournalEntry>() + 1;
    let (ready, admitted) = mpsc::sync_channel(3);
    let (release, released) = mpsc::sync_channel::<()>(0);
    let (started, wait) = mpsc::sync_channel::<()>(0);
    assert!(db
        .queue
        .as_ref()
        .unwrap()
        .try_send(Box::new(move |_| {
            started.send(()).unwrap();
            let _ = released.recv();
        }))
        .is_ok());
    wait.recv().unwrap();
    thread::scope(|scope| {
        for _ in 0..3 {
            let ready = ready.clone();
            let db = &db;
            scope.spawn(move || {
                let reservation = db.reserve(page_bytes).unwrap();
                let mut out = Vec::with_capacity(MAX_PAGE_RECORDS);
                ready.send(()).unwrap();
                db.run(&reservation, move |connection| {
                    sqlite::page(
                        connection,
                        "s",
                        sqlite::Query::Ingest(0),
                        MAX_PAGE_RECORDS,
                        &mut out,
                    )?;
                    Ok(out)
                })
                .unwrap();
            });
        }
        for _ in 0..3 {
            admitted.recv().unwrap();
        }
        assert_eq!(db.usage.lock().unwrap().items, 3);
        let mut out = Vec::new();
        assert_eq!(
            db.read_events_into("s", 0, MAX_PAGE_RECORDS, &mut out),
            Err(JournalError::QueueFull)
        );
        drop(release);
    });
    let mut out = Vec::new();
    db.read_events_into("s", 0, MAX_PAGE_RECORDS, &mut out)
        .unwrap();
    assert!(out.is_empty());
}

#[test]
fn page_ignores_excess_caller_capacity_and_rejects_oversized_database_values() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    db.append("s", &[record(1)]).unwrap();
    let mut out = Vec::with_capacity(MAX_PAGE_RECORDS + 1);
    db.read_events_into("s", 0, 1, &mut out).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out.capacity() <= MAX_PAGE_RECORDS);

    let normal_capacity = out.capacity();
    db.read_events_into("s", 0, 1, &mut out).unwrap();
    assert_eq!(out.capacity(), normal_capacity);

    let key = key("n", "c", 1);
    db.append("source", &[record(1)]).unwrap();
    let projection = key.clone();
    db.run(&db.reserve(0).unwrap(), move |connection| {
        connection.execute(
            "INSERT INTO journal_input (stream, seq, event_time, revision, payload)
             VALUES ('corrupt', ?1, 0, 0, zeroblob(?2))",
            params![i64::MIN + 1, (MAX_COMMAND_BYTES + 1) as i64],
        )?;
        connection.execute(
            "INSERT INTO journal_checkpoint (namespace, consumer, generation, stream, applied_seq, state)
             VALUES (?1, ?2, ?3, ?4, ?5, zeroblob(?6))",
            params![projection.namespace, projection.consumer_id, i64::MIN + 1,
                    projection.stream, i64::MIN + 1, (MAX_PAYLOAD_BYTES + 1) as i64],
        )?;
        connection.execute(
            "INSERT INTO journal_outbox (namespace, id, payload) VALUES ('n', 'bad', zeroblob(?1))",
            [(MAX_COMMAND_BYTES + 1) as i64],
        )?;
        Ok(())
    }).unwrap();
    assert!(matches!(
        db.read_events_into("corrupt", 0, 1, &mut out),
        Err(JournalError::Storage(_))
    ));
    assert!(out.is_empty());
    assert!(matches!(
        db.checkpoint(&key, None),
        Err(JournalError::Storage(_))
    ));
    assert!(matches!(
        db.pending_outbox("n", 1),
        Err(JournalError::Storage(_))
    ));
    assert_eq!(db.usage.lock().unwrap().items, 0);
    assert_eq!(db.cursor("s").unwrap(), 1);
}

#[test]
fn rejects_unknown_schema_and_does_not_adopt_unrelated_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteJournal::open(dir.path().join("journal.sqlite")).unwrap();
    assert!(matches!(
        SqliteJournal::open(dir.path().join("journal.sqlite")),
        Err(JournalError::StoreBusy)
    ));
    db.run(&db.reserve(0).unwrap(), |connection| {
        connection.pragma_update(None, "user_version", 100)?;
        Ok(())
    })
    .unwrap();
    drop(db);
    assert!(matches!(
        SqliteJournal::open(dir.path().join("journal.sqlite")),
        Err(JournalError::UnsupportedSchema(100))
    ));
    let other = dir.path().join("other.sqlite");
    let db = Connection::open(&other).unwrap();
    db.execute("CREATE TABLE unrelated (id INTEGER PRIMARY KEY)", [])
        .unwrap();
    drop(db);
    assert!(matches!(
        SqliteJournal::open(&other),
        Err(JournalError::Storage(_))
    ));
    let db = Connection::open(other).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM unrelated", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

const OWNER_TEST_PATH: &str = "TERMINAL_STORAGE_OWNER_TEST_DB";

#[test]
fn crash_helper() {
    let Some(path) = std::env::var_os(OWNER_TEST_PATH) else {
        return;
    };
    let db = SqliteJournal::open(Path::new(&path)).unwrap();
    db.append("source", &[record(42), record(43)]).unwrap();
    let consumer = key("LIVE", "graph", 1);
    db.commit(&consumer, 0, &checkpoint(42, 4), &[effect("unacked", 5)])
        .unwrap();
    db.run(&db.reserve(0).unwrap(), |connection| {
        let tx = connection.transaction()?;
        tx.execute("UPDATE journal_checkpoint SET state = x'ff'", [])?;
        tx.execute("UPDATE journal_outbox SET delivered = 1", [])?;
        println!("JOURNAL-WRITER-READY");
        io::stdout().flush().unwrap();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line).unwrap();
        drop(tx);
        Ok(())
    })
    .unwrap();
}

#[test]
fn rejects_second_process_and_recovers_commits_after_forced_exit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.sqlite");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::crash_helper", "--nocapture"])
        .env(OWNER_TEST_PATH, &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let ready = output
        .lines()
        .any(|line| line.unwrap().contains("JOURNAL-WRITER-READY"));
    let second = if ready {
        SqliteJournal::open(&path).err()
    } else {
        None
    };
    let _ = child.kill();
    let status = child.wait().unwrap();
    assert!(ready && !status.success());
    assert_eq!(second, Some(JournalError::StoreBusy));
    let db = SqliteJournal::open(&path).unwrap();
    assert_eq!(db.cursor("source").unwrap(), 43);
    let consumer = key("LIVE", "graph", 1);
    assert_eq!(
        db.checkpoint(&consumer, None).unwrap(),
        Some(checkpoint(42, 4))
    );
    assert_eq!(
        db.pending_outbox("LIVE", 5).unwrap(),
        [effect("unacked", 5)]
    );
    assert_eq!(db.read("source", 42, 8).unwrap(), [record(43)]);
    assert_eq!(
        db.commit(&consumer, 42, &checkpoint(43, 6), &[]).unwrap(),
        ApplyOutcome::Committed
    );
}
