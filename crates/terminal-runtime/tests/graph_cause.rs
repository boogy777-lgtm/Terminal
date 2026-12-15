//! The production candle path has a read-only publication channel, not a
//! generic graph-event bus. This fixture exercises that path and its restart.
use std::sync::{Arc, Mutex};
use terminal_application::{
    journal::{
        ApplyOutcome, Checkpoint, HistoryRange, Journal, JournalEntry, JournalError, OutboxMessage,
        ProjectionKey, Record, RecoveryJournal,
    },
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Delivery, Quality},
};
use terminal_domain::Bar;
use terminal_runtime::{ClosedBar, Profile, Runtime};

#[derive(Default)]
struct Stored {
    events: Vec<JournalEntry>,
    checkpoint: Option<Checkpoint>,
}

#[derive(Clone, Default)]
struct JournalFixture(Arc<Mutex<Stored>>);

impl Journal for JournalFixture {
    fn append(&self, _: &str, _: &[Record]) -> Result<(), JournalError> {
        unreachable!("this path appends enveloped events")
    }

    fn read(&self, _: &str, _: u64, _: usize) -> Result<Vec<Record>, JournalError> {
        unreachable!("this path reads enveloped events")
    }

    fn cursor(&self, _: &str) -> Result<u64, JournalError> {
        Ok(self.0.lock().unwrap().events.len() as u64)
    }
}

impl RecoveryJournal for JournalFixture {
    fn append_events(&self, _: &str, events: &[JournalEntry]) -> Result<(), JournalError> {
        let mut stored = self.0.lock().unwrap();
        for event in events {
            assert_eq!(event.record.sequence, stored.events.len() as u64 + 1);
            stored.events.push(event.clone());
        }
        Ok(())
    }

    fn read_events_into(
        &self,
        _: &str,
        after: u64,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError> {
        let stored = self.0.lock().unwrap();
        out.clear();
        out.extend(
            stored
                .events
                .iter()
                .filter(|entry| entry.record.sequence > after)
                .take(limit)
                .cloned(),
        );
        Ok(())
    }

    fn history_into(
        &self,
        _: &str,
        range: HistoryRange,
        limit: usize,
        out: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError> {
        let stored = self.0.lock().unwrap();
        out.clear();
        // This fixture contains only unique, chronologically ordered candles.
        out.extend(
            stored
                .events
                .iter()
                .filter(|entry| {
                    let record = &entry.record;
                    record.timestamp >= range.from
                        && record.timestamp < range.to
                        && record.sequence <= range.ingested_through.unwrap_or(u64::MAX)
                        && range.after.is_none_or(|after| {
                            (record.timestamp, record.sequence) > (after.timestamp, after.sequence)
                        })
                })
                .take(limit)
                .cloned(),
        );
        Ok(())
    }

    fn checkpoint(
        &self,
        _: &ProjectionKey,
        at_or_before: Option<u64>,
    ) -> Result<Option<Checkpoint>, JournalError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .checkpoint
            .clone()
            .filter(|checkpoint| checkpoint.applied_cursor <= at_or_before.unwrap_or(u64::MAX)))
    }

    fn commit(
        &self,
        _: &ProjectionKey,
        expected: u64,
        checkpoint: &Checkpoint,
        outbox: &[OutboxMessage],
    ) -> Result<ApplyOutcome, JournalError> {
        let mut stored = self.0.lock().unwrap();
        assert_eq!(
            stored.checkpoint.as_ref().map_or(0, |c| c.applied_cursor),
            expected
        );
        assert!(outbox.is_empty(), "fixture has no EMA21 alert");
        stored.checkpoint = Some(checkpoint.clone());
        Ok(ApplyOutcome::Committed)
    }

    fn pending_outbox(&self, _: &str, _: usize) -> Result<Vec<OutboxMessage>, JournalError> {
        Ok(Vec::new())
    }

    fn acknowledge_outbox(&self, _: &str, _: &str) -> Result<(), JournalError> {
        unreachable!("fixture has no outbox")
    }
}

#[test]
fn candle_subscribers_and_restart_do_not_reapply_a_cause() {
    let journal = JournalFixture::default();
    let profile = Profile {
        binding: Binding {
            namespace: "fixture".into(),
            instance: "one".into(),
            instrument: "test".into(),
            series: "daily".into(),
            timeframe: "d1".into(),
        },
        revision: 1,
        periods: vec![2],
        quality: Quality::Demo,
        budget: 4 * 1024 * 1024,
    };
    let bar = |date: &str, close| ClosedBar {
        bar: Bar {
            date: date.into(),
            open: close,
            high: close,
            low: close,
            close,
            volume: 1,
        },
        revision: 1,
        available_at: 1,
    };
    let first = bar("2024-01-01", 100);
    let second = bar("2024-01-02", 200);
    let mut runtime = Runtime::open(journal.clone(), profile.clone()).unwrap();
    let mut subscriber = runtime.subscribe().unwrap();
    assert_eq!(runtime.ingest(std::slice::from_ref(&first)).unwrap(), 1);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.ingest(std::slice::from_ref(&first)).unwrap(), 0);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    let conflicting = bar("2024-01-01", 101);
    assert!(matches!(
        runtime.ingest(&[conflicting]),
        Err(terminal_runtime::Error::Conflict(_))
    ));
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.ingest(std::slice::from_ref(&second)).unwrap(), 1);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Next(_)));
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    let snapshot = runtime.snapshot().unwrap();
    assert_eq!(snapshot.seq, 2);
    assert_eq!(snapshot.ema, [(2, Some(150.0))]);
    drop(runtime);

    let mut restored = Runtime::open(journal.clone(), profile).unwrap();
    assert_eq!(restored.snapshot().unwrap().as_ref(), snapshot.as_ref());
    assert_eq!(restored.ingest(std::slice::from_ref(&second)).unwrap(), 0);
    assert_eq!(restored.snapshot().unwrap().as_ref(), snapshot.as_ref());
    assert_eq!(journal.0.lock().unwrap().events.len(), 2);
}
