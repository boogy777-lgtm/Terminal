//! The production candle path has a read-only publication channel, not a
//! generic graph-event bus. This fixture exercises that path and its restart.
#[path = "../src/journal_fixture.rs"]
mod journal_fixture;

use journal_fixture::{close, profile};
use terminal_application::{
    journal::{
        ApplyOutcome, Checkpoint, HistoryRange, Journal, JournalEntry, JournalError, OutboxMessage,
        ProjectionKey, Record, RecoveryJournal,
    },
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Delivery},
};
use terminal_domain::identity::{
    Adjustment, Channel, InstrumentId, Label, PriceBasis, PriceUnit, Product, QuantityUnit,
    Resolution, SeriesId, SeriesShape, SeriesSource, Versioned,
};
use terminal_runtime::{ClosedBar, Profile, Runtime};
use terminal_storage::memory::MemoryJournal;

fn series() -> SeriesId {
    let label = |s| Label::new(s).unwrap();
    SeriesId {
        shape: SeriesShape {
            instrument: InstrumentId {
                venue: label("MOEX"),
                board: label("TQBR"),
                code: label("test"),
                product: Product::Stock,
            },
            channel: Channel::Candles,
            price_basis: PriceBasis::LastTrade,
            price_unit: PriceUnit::Currency(label("RUB")),
            quantity_unit: QuantityUnit::Shares,
            adjustment: Adjustment::Raw,
            resolution: Resolution::Calendar(Versioned {
                id: label("day"),
                version: 1,
            }),
            calendar: Some(Versioned {
                id: label("MOEX"),
                version: 1,
            }),
        },
        source: SeriesSource::Provider(label("provider")),
    }
}

// Any access is a failure: invalid bound identities must be rejected first.
struct UnreadableJournal;

impl Journal for UnreadableJournal {
    fn append(&self, _: &str, _: &[Record]) -> Result<(), JournalError> {
        panic!("journal accessed")
    }
    fn read(&self, _: &str, _: u64, _: usize) -> Result<Vec<Record>, JournalError> {
        panic!("journal accessed")
    }
    fn cursor(&self, _: &str) -> Result<u64, JournalError> {
        panic!("journal accessed")
    }
}

impl RecoveryJournal for UnreadableJournal {
    fn append_events(&self, _: &str, _: &[JournalEntry]) -> Result<(), JournalError> {
        panic!("journal accessed")
    }
    fn read_events_into(
        &self,
        _: &str,
        _: u64,
        _: usize,
        _: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError> {
        panic!("journal accessed")
    }
    fn history_into(
        &self,
        _: &str,
        _: HistoryRange,
        _: usize,
        _: &mut Vec<JournalEntry>,
    ) -> Result<(), JournalError> {
        panic!("journal accessed")
    }
    fn checkpoint(
        &self,
        _: &ProjectionKey,
        _: Option<u64>,
    ) -> Result<Option<Checkpoint>, JournalError> {
        panic!("journal accessed")
    }
    fn commit(
        &self,
        _: &ProjectionKey,
        _: u64,
        _: &Checkpoint,
        _: &[OutboxMessage],
    ) -> Result<ApplyOutcome, JournalError> {
        panic!("journal accessed")
    }
    fn pending_outbox(&self, _: &str, _: usize) -> Result<Vec<OutboxMessage>, JournalError> {
        panic!("journal accessed")
    }
    fn acknowledge_outbox(&self, _: &str, _: &str) -> Result<(), JournalError> {
        panic!("journal accessed")
    }
}

#[test]
fn candle_subscribers_and_restart_do_not_reapply_a_cause() {
    let journal = MemoryJournal::default();
    let profile = profile();
    let first = close(0);
    let second = close(1);
    let mut runtime = Runtime::open(journal.clone(), profile.clone()).unwrap();
    let mut subscriber = runtime.subscribe().unwrap();
    assert_eq!(runtime.ingest(std::slice::from_ref(&first)).unwrap(), 1);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Resync(_)));
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    assert_eq!(runtime.ingest(std::slice::from_ref(&first)).unwrap(), 0);
    assert!(matches!(subscriber.poll().unwrap(), Delivery::Unchanged));
    let mut conflicting = close(0);
    conflicting.bar.open = 101;
    conflicting.bar.high = 101;
    conflicting.bar.low = 101;
    conflicting.bar.close = 101;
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
    assert!(matches!(
        restored.historical(3),
        Err(terminal_runtime::Error::Invalid(_))
    ));
    assert_eq!(restored.ingest(&[close(2)]).unwrap(), 1);
    assert_eq!(restored.snapshot().unwrap().seq, 3);
}

#[test]
fn bound_cause_survives_late_insert_correction_activation_and_reopen() {
    let journal = MemoryJournal::default();
    let series = series();
    let mut profile = profile();
    profile.binding.series = series.key();
    assert!(Runtime::open(journal.clone(), profile.clone()).is_err());
    let mut runtime =
        Runtime::open_bound(journal.clone(), profile.clone(), series.clone()).unwrap();
    let a = close(0);
    let c = close(2);
    runtime.ingest(&[a.clone(), c.clone()]).unwrap();
    let first = runtime.evaluation(&a.bar.date).unwrap().unwrap().1;
    let last = runtime.evaluation(&c.bar.date).unwrap().unwrap().1;
    assert_eq!((first.generation, first.sequence, last.sequence), (1, 1, 2));
    let mut b = close(1);
    b.available_at = 4;
    runtime.ingest(&[b.clone()]).unwrap();
    assert_eq!(runtime.evaluation(&c.bar.date).unwrap().unwrap().1, last);
    assert_eq!(
        runtime.evaluation(&b.bar.date).unwrap().unwrap().1.sequence,
        3
    );
    let mut corrected = a.clone();
    corrected.revision = 2;
    corrected.available_at = 5;
    corrected.bar.close += 1;
    corrected.bar.high += 1;
    runtime.ingest(&[corrected]).unwrap();
    assert_eq!(
        runtime.evaluation(&a.bar.date).unwrap().unwrap().1.sequence,
        4
    );
    assert_eq!(runtime.evaluation(&c.bar.date).unwrap().unwrap().1, last);
    runtime.configure(1, vec![3], 6).unwrap();
    let (stream, id) = runtime.evaluation(&c.bar.date).unwrap().unwrap();
    let stream = stream.to_owned();
    assert_eq!((id.generation, id.sequence), (2, 2));
    assert_eq!(
        runtime.evaluation(&a.bar.date).unwrap().unwrap().1.sequence,
        4
    );
    assert_eq!(runtime.historical(2).unwrap().unwrap().seq, 2);
    drop(runtime);
    let mut restored = Runtime::open_bound(journal, profile, series).unwrap();
    let (restored_stream, restored_id) = restored.evaluation(&c.bar.date).unwrap().unwrap();
    assert_eq!(restored_stream, stream);
    assert_eq!(restored_id, id);
    assert_eq!(
        restored
            .evaluation(&a.bar.date)
            .unwrap()
            .unwrap()
            .1
            .sequence,
        4
    );
    assert_eq!(restored.ingest(&[b]).unwrap(), 0);
}

#[test]
fn bound_series_rejects_mismatches_and_incomplete_versions() {
    let journal = MemoryJournal::default();
    let mut profile = profile();
    let series = series();
    profile.binding.series = series.key();
    let mut wrong = profile.clone();
    wrong.binding.instrument = "other".into();
    assert!(Runtime::open_bound(journal.clone(), wrong, series.clone()).is_err());
    let mut wrong = profile.clone();
    wrong.binding.series.push('x');
    assert!(Runtime::open_bound(journal.clone(), wrong, series.clone()).is_err());
    let mut invalid = series.clone();
    invalid.shape.calendar.as_mut().unwrap().version = 0;
    let mut matching = profile.clone();
    matching.binding.series = invalid.key();
    assert!(Runtime::open_bound(journal.clone(), matching, invalid).is_err());
    let mut wrong = profile.clone();
    wrong.binding.timeframe = "h1".into();
    assert!(Runtime::open_bound(journal.clone(), wrong, series.clone()).is_err());
    let mut invalid = series.clone();
    invalid.shape.price_unit = PriceUnit::Currency(Label::new("USD").unwrap());
    let mut matching = profile.clone();
    matching.binding.series = invalid.key();
    assert!(Runtime::open_bound(journal.clone(), matching, invalid).is_err());
    let mut invalid = series;
    invalid.shape.adjustment = Adjustment::Unspecified;
    profile.binding.series = invalid.key();
    assert!(Runtime::open_bound(journal, profile, invalid).is_err());
}

#[test]
fn bound_fixed_86400_seconds_is_not_calendar_daily() {
    let mut series = series();
    series.shape.resolution = Resolution::Seconds(std::num::NonZeroU32::new(86_400).unwrap());
    let mut profile = profile();
    profile.binding.series = series.key();
    assert!(matches!(
        Runtime::open_bound(UnreadableJournal, profile, series),
        Err(terminal_runtime::Error::Invalid("series binding"))
    ));
}

#[test]
fn zero_identity_versions_are_rejected_before_journal_access() {
    let original = series();
    let version = || Versioned {
        id: Label::new("rule").unwrap(),
        version: 0,
    };
    let mut invalid = Vec::new();
    let mut candidate = original.clone();
    candidate.shape.calendar.as_mut().unwrap().version = 0;
    invalid.push(candidate);
    let mut candidate = original.clone();
    candidate.shape.resolution = Resolution::Calendar(version());
    invalid.push(candidate);
    for adjustment in [
        Adjustment::CorporateActions(version()),
        Adjustment::ContinuousFuture(version()),
        Adjustment::Transformed(version()),
    ] {
        let mut candidate = original.clone();
        candidate.shape.adjustment = adjustment;
        invalid.push(candidate);
    }
    let mut candidate = original.clone();
    candidate.source = SeriesSource::Composite(version());
    invalid.push(candidate);
    for product in [
        Product::Synthetic {
            formula: Label::new("formula").unwrap(),
            version: 0,
        },
        Product::Registered {
            schema: Label::new("schema").unwrap(),
            version: 0,
            key: Label::new("key").unwrap(),
        },
    ] {
        let mut underlying = original.shape.instrument.clone();
        underlying.product = product;
        let mut candidate = original.clone();
        candidate.shape.instrument.product = Product::Cfd {
            underlying: Box::new(underlying),
        };
        invalid.push(candidate);
    }
    for candidate in invalid {
        let mut profile = profile();
        profile.binding.series = candidate.key();
        assert!(matches!(
            Runtime::open_bound(UnreadableJournal, profile, candidate),
            Err(terminal_runtime::Error::Invalid("series binding"))
        ));
    }
}

#[test]
fn evaluation_identity_is_scoped_by_full_stream() {
    let journal = MemoryJournal::default();
    let series = series();
    let mut profile = profile();
    profile.binding.series = series.key();
    let mut other = profile.clone();
    other.binding.instance = "other".into();
    let mut first = Runtime::open_bound(journal.clone(), profile, series.clone()).unwrap();
    let mut second = Runtime::open_bound(journal, other, series).unwrap();
    let candle = close(0);
    first.ingest(std::slice::from_ref(&candle)).unwrap();
    second.ingest(std::slice::from_ref(&candle)).unwrap();
    let (a_stream, a_id) = first.evaluation(&candle.bar.date).unwrap().unwrap();
    let (b_stream, b_id) = second.evaluation(&candle.bar.date).unwrap().unwrap();
    assert_eq!(a_id, b_id);
    assert_ne!(a_stream, b_stream);
}

#[test]
fn bound_outbox_uses_evaluation_cause_without_duplicates() {
    let journal = MemoryJournal::default();
    let series = series();
    let mut profile = profile();
    profile.binding.series = series.key();
    profile.periods = vec![21];
    let mut runtime =
        Runtime::open_bound(journal.clone(), profile.clone(), series.clone()).unwrap();
    let seed: Vec<_> = (0..21).map(close).collect();
    runtime.ingest(&seed).unwrap();
    runtime.configure(1, vec![21, 2], 22).unwrap();
    let mut observed = close(21);
    observed.available_at = 23;
    observed.bar.open = 1;
    observed.bar.high = 1;
    observed.bar.low = 1;
    observed.bar.close = 1;
    runtime
        .ingest_observed(&observed, 1_800_000_000_000)
        .unwrap();
    let evaluation = runtime.evaluation(&observed.bar.date).unwrap().unwrap().1;
    assert_eq!((evaluation.generation, evaluation.sequence), (2, 23));
    let messages = runtime.pending_alerts(10).unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].id.ends_with(":23"));
    let payload: serde_json::Value = serde_json::from_slice(&messages[0].payload).unwrap();
    assert_eq!(payload["version"], 1);
    assert_eq!(payload["cursor"], "23");
    let mut correction = seed[0].clone();
    correction.revision = 2;
    correction.available_at = 24;
    correction.bar.close += 1;
    correction.bar.high += 1;
    runtime.ingest(&[correction]).unwrap();
    assert_eq!(
        runtime.evaluation(&observed.bar.date).unwrap().unwrap().1,
        evaluation
    );
    assert_eq!(runtime.pending_alerts(10).unwrap(), messages);
    drop(runtime);
    let mut restored = Runtime::open_bound(journal, profile, series).unwrap();
    assert_eq!(
        restored.evaluation(&observed.bar.date).unwrap().unwrap().1,
        evaluation
    );
    assert_eq!(restored.pending_alerts(10).unwrap(), messages);
    assert_eq!(
        restored
            .ingest_observed(&observed, 1_800_000_000_000)
            .unwrap(),
        0
    );
    assert_eq!(restored.pending_alerts(10).unwrap(), messages);
}
