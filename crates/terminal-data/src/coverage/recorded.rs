//! Durable, coverage-only backfills. A journal stream has a single writer.
use super::*;
use crate::journal::{Acceptance, CandlePartition, Payload};
use serde::{de::SeqAccess, Deserialize, Deserializer, Serialize};
use std::{
    fmt, io,
    num::{NonZeroU32, NonZeroU64},
};
use terminal_application::journal::{
    ApplyOutcome, Checkpoint, JournalError, ProjectionKey, Record, RecoveryJournal,
};

mod current;
mod pull;
pub use current::{CurrentRefreshError, CurrentStatus, RecordedCatchUp};
pub use pull::{PullPause, PullStatus, PullWait, RecordedPull};

const MAX_PAGES: usize = 4096;
const MAX_ROWS: usize = 128;
const MAX_SLOTS: usize = 16384;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_SCAN_BYTES: usize = 8 * MAX_BYTES;
const CONSUMER: &str = "terminal.recorded-coverage/1";

#[derive(Debug)]
pub enum RecordedError {
    Evidence(CoverageError),
    Journal(JournalError),
    Handoff(crate::recovery::HandoffError),
    Corrupt,
    ReopenRequired,
}

impl fmt::Display for RecordedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for RecordedError {}
impl From<JournalError> for RecordedError {
    fn from(value: JournalError) -> Self {
        Self::Journal(value)
    }
}
impl From<CoverageError> for RecordedError {
    fn from(value: CoverageError) -> Self {
        Self::Evidence(value)
    }
}

/// A durable job for verified coverage only; this does not publish market effects.
pub struct RecordedBackfill<'a> {
    journal: &'a dyn RecoveryJournal,
    key: ProjectionKey,
    job: Backfill,
    normalization: NonZeroU32,
    blocked: bool,
}

impl<'a> RecordedBackfill<'a> {
    pub fn open(
        journal: &'a dyn RecoveryJournal,
        mut request: HistoryRequest,
        namespace: &Label,
        normalization: NonZeroU32,
        generation: NonZeroU64,
    ) -> Result<Self, RecordedError> {
        if request.slots.len() > MAX_SLOTS {
            return Err(CoverageError::LimitsExceeded.into());
        }
        request.slots = request.slots.into_boxed_slice().into_vec();
        let partition = CandlePartition::new(&request, namespace, normalization)
            .map_err(|_| RecordedError::Corrupt)?;
        let key = ProjectionKey {
            namespace: namespace.as_str().to_owned(),
            consumer_id: CONSUMER.to_owned(),
            config_generation: generation.get(),
            stream: format!("recorded-coverage/1/{}/{}", generation, partition.key()),
        };
        if key.stream.len() > 8192 {
            return Err(CoverageError::LimitsExceeded.into());
        }
        let mut job = Backfill::new(
            request,
            NonZeroUsize::new(MAX_PAGES).unwrap(),
            NonZeroUsize::new(MAX_ROWS).unwrap(),
        );
        let head = journal.cursor(&key.stream)?;
        if head > MAX_PAGES as u64 {
            return Err(RecordedError::Corrupt);
        }
        scan(journal, &key.stream, 0, head, 8, |record| {
            let page = decode_page(&job.request, namespace, normalization, &key.stream, record)?;
            job.validate_page(&page)
                .map_err(|_| RecordedError::Corrupt)?;
            job.publish_page(page);
            Ok(())
        })?;
        if journal.cursor(&key.stream)? != head || !journal.read(&key.stream, head, 1)?.is_empty() {
            return Err(RecordedError::Corrupt);
        }
        if let Some(checkpoint) = journal.checkpoint(&key, None)? {
            if checkpoint.applied_cursor != head
                || head == 0
                || !job.complete()
                || checkpoint.state != checkpoint_state(&key, &job.request, head)?
            {
                return Err(RecordedError::Corrupt);
            }
            job.applied = head as usize;
        }
        Ok(Self {
            journal,
            key,
            job,
            normalization,
            blocked: false,
        })
    }

    pub fn job(&self) -> &Backfill {
        &self.job
    }
    pub fn key(&self) -> &ProjectionKey {
        &self.key
    }

    pub fn ingest(&mut self, page: HistoryPage) -> Result<bool, RecordedError> {
        if self.blocked {
            return Err(RecordedError::ReopenRequired);
        }
        if self
            .job
            .last_page
            .as_ref()
            .is_some_and(|last| same_page(last, &page))
        {
            return Ok(false);
        }
        self.job.validate_page(&page)?;
        self.write_validated(&mut Some(page))?;
        Ok(true)
    }

    // The exclusive owner retains the validated page until the journal
    // confirms acceptance. QueueFull cannot advance or mutate the job.
    fn write_validated(&mut self, pending: &mut Option<HistoryPage>) -> Result<(), RecordedError> {
        if self.blocked {
            return Err(RecordedError::ReopenRequired);
        }
        let page = pending.as_mut().expect("validated page");
        page.candles = std::mem::take(&mut page.candles)
            .into_boxed_slice()
            .into_vec();
        let namespace = Label::new(&self.key.namespace).map_err(|_| RecordedError::Corrupt)?;
        let partition = CandlePartition::new(&self.job.request, &namespace, self.normalization)
            .map_err(|_| RecordedError::Corrupt)?;
        let sequence = self.job.ingested as u64 + 1;
        let record = encode_page(
            &self.job.request,
            &partition,
            &self.key.stream,
            page,
            sequence,
        )?;
        if self.journal.cursor(&self.key.stream)? != sequence - 1 {
            self.blocked = true;
            return Err(RecordedError::Corrupt);
        }
        append_confirmed(self.journal, &self.key.stream, record, &mut self.blocked)?;
        self.job
            .publish_page(pending.take().expect("confirmed page"));
        self.blocked = false;
        Ok(())
    }

    pub fn apply(&mut self) -> Result<bool, RecordedError> {
        if self.blocked {
            return Err(RecordedError::ReopenRequired);
        }
        if self.job.applied == self.job.ingested {
            return Ok(false);
        }
        if !self.job.complete() {
            return Err(CoverageError::InvalidAppliedCursor.into());
        }
        let cursor = self.job.ingested as u64;
        let checkpoint = Checkpoint {
            applied_cursor: cursor,
            state: checkpoint_state(&self.key, &self.job.request, cursor)?,
        };
        if self.journal.cursor(&self.key.stream)? != cursor {
            self.blocked = true;
            return Err(RecordedError::Corrupt);
        }
        self.blocked = true;
        let outcome = match self.journal.commit(&self.key, 0, &checkpoint, &[]) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.blocked = error != JournalError::QueueFull;
                return Err(error.into());
            }
        };
        match outcome {
            ApplyOutcome::Committed => {}
            ApplyOutcome::AlreadyApplied => {
                if self.journal.checkpoint(&self.key, None)? != Some(checkpoint) {
                    return Err(RecordedError::Corrupt);
                }
            }
        }
        self.job.applied = self.job.ingested;
        self.blocked = false;
        Ok(true)
    }
}

fn append_confirmed(
    journal: &dyn RecoveryJournal,
    stream: &str,
    record: Record,
    blocked: &mut bool,
) -> Result<(), RecordedError> {
    let sequence = record.sequence;
    *blocked = true;
    if let Err(error) = journal.append(stream, &[record]) {
        *blocked = error != JournalError::QueueFull;
        return Err(error.into());
    }
    if journal.cursor(stream)? != sequence {
        return Err(RecordedError::Corrupt);
    }
    Ok(())
}

fn scan(
    journal: &dyn RecoveryJournal,
    stream: &str,
    mut after: u64,
    through: u64,
    page_limit: usize,
    mut visit: impl FnMut(&Record) -> Result<(), RecordedError>,
) -> Result<(), RecordedError> {
    if after > through || page_limit == 0 {
        return Err(RecordedError::Corrupt);
    }
    while after < through {
        let limit = (through - after).min(page_limit as u64) as usize;
        let records = journal.read(stream, after, limit)?;
        if records.is_empty() || records.len() > limit {
            return Err(RecordedError::Corrupt);
        }
        let mut bytes = 0usize;
        for record in &records {
            bytes = bytes
                .checked_add(record.payload.len())
                .filter(|&n| n <= MAX_SCAN_BYTES)
                .ok_or(RecordedError::Corrupt)?;
            if after.checked_add(1) != Some(record.sequence) || record.sequence > through {
                return Err(RecordedError::Corrupt);
            }
            visit(record)?;
            after = record.sequence;
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageWire {
    schema: u32,
    partition: String,
    stream: String,
    range: [i64; 2],
    schedule: Option<Bounded<[i64; 2], MAX_SLOTS>>,
    cursor: Option<String>,
    end: EndWire,
    candles: Bounded<Payload, MAX_ROWS>,
}

#[derive(Serialize, Deserialize)]
enum EndWire {
    Next(String),
    VerifiedCursor,
    EmptyOffsetProbe,
    UnpaginatedResponse,
    Unknown,
}

#[derive(Serialize)]
#[serde(transparent)]
struct Bounded<T, const N: usize>(Vec<T>);

impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Bounded<T, N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<T, const N: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> serde::de::Visitor<'de> for Visitor<T, N> {
            type Value = Bounded<T, N>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "at most {N} items")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element()? {
                    if values.len() == N {
                        return Err(serde::de::Error::custom("item limit"));
                    }
                    values.push(value);
                }
                Ok(Bounded(values))
            }
        }
        deserializer.deserialize_seq(Visitor::<T, N>(std::marker::PhantomData))
    }
}

fn range(range: TimeRange) -> [i64; 2] {
    [range.start(), range.end()]
}
fn schedule(request: &HistoryRequest) -> Bounded<[i64; 2], MAX_SLOTS> {
    Bounded(request.slots.iter().copied().map(range).collect())
}

fn encode_page(
    request: &HistoryRequest,
    partition: &CandlePartition<'_>,
    stream: &str,
    page: &HistoryPage,
    sequence: u64,
) -> Result<Record, RecordedError> {
    if page
        .cursor
        .as_ref()
        .is_some_and(|c| c.as_str().len() > MAX_BYTES)
        || matches!(&page.end, PageEnd::Next(c) if c.as_str().len() > MAX_BYTES)
    {
        return Err(CoverageError::LimitsExceeded.into());
    }
    let stamp = Acceptance {
        sequence: NonZeroU64::new(sequence).ok_or(RecordedError::Corrupt)?,
        source_sequence: None,
        revision: 0,
        available_at: None,
    };
    let mut candles = Vec::with_capacity(page.candles.len());
    let mut payload_bytes = 0usize;
    for candle in &page.candles {
        payload_bytes = payload_bytes
            .checked_add(partition.key().len())
            .and_then(|n| n.checked_add(candle.provenance.native_id.as_str().len()))
            .ok_or(CoverageError::LimitsExceeded)?;
        if payload_bytes > MAX_BYTES {
            return Err(CoverageError::LimitsExceeded.into());
        }
        let payload = partition
            .to_payload(&page.series, candle, stamp)
            .map_err(|_| RecordedError::Corrupt)?;
        payload.check_size().map_err(|_| RecordedError::Corrupt)?;
        candles.push(payload);
    }
    let end = match &page.end {
        PageEnd::Next(value) => EndWire::Next(value.as_str().to_owned()),
        PageEnd::End(Terminator::VerifiedCursor) => EndWire::VerifiedCursor,
        PageEnd::End(Terminator::EmptyOffsetProbe) => EndWire::EmptyOffsetProbe,
        PageEnd::End(Terminator::UnpaginatedResponse) => EndWire::UnpaginatedResponse,
        PageEnd::Unknown => EndWire::Unknown,
    };
    let wire = PageWire {
        schema: 1,
        partition: partition.key().to_owned(),
        stream: stream.to_owned(),
        range: range(request.range),
        schedule: (sequence == 1).then(|| schedule(request)),
        cursor: page.cursor.as_ref().map(|c| c.as_str().to_owned()),
        end,
        candles: Bounded(candles),
    };
    Ok(Record {
        sequence,
        timestamp: request.range.start(),
        revision: 0,
        payload: bounded_encode(&wire)?,
    })
}

fn decode_page(
    request: &HistoryRequest,
    namespace: &Label,
    normalization: NonZeroU32,
    stream: &str,
    record: &Record,
) -> Result<HistoryPage, RecordedError> {
    if record.payload.len() > MAX_BYTES
        || record.sequence == 0
        || record.sequence > MAX_PAGES as u64
        || record.timestamp != request.range.start()
        || record.revision != 0
    {
        return Err(RecordedError::Corrupt);
    }
    let wire: PageWire =
        serde_json::from_slice(&record.payload).map_err(|_| RecordedError::Corrupt)?;
    let partition = CandlePartition::new(request, namespace, normalization)
        .map_err(|_| RecordedError::Corrupt)?;
    if wire.schema != 1
        || wire.partition != partition.key()
        || wire.stream != stream
        || wire.range != range(request.range)
        || match &wire.schedule {
            Some(slots) => {
                record.sequence != 1
                    || !slots
                        .0
                        .iter()
                        .copied()
                        .eq(request.slots.iter().copied().map(range))
            }
            None => record.sequence == 1,
        }
    {
        return Err(RecordedError::Corrupt);
    }
    let cursor = wire
        .cursor
        .map(|s| Label::new(&s).map_err(|_| RecordedError::Corrupt))
        .transpose()?;
    let end = match wire.end {
        EndWire::Next(s) => PageEnd::Next(Label::new(&s).map_err(|_| RecordedError::Corrupt)?),
        EndWire::VerifiedCursor => PageEnd::End(Terminator::VerifiedCursor),
        EndWire::EmptyOffsetProbe => PageEnd::End(Terminator::EmptyOffsetProbe),
        EndWire::UnpaginatedResponse => PageEnd::End(Terminator::UnpaginatedResponse),
        EndWire::Unknown => PageEnd::Unknown,
    };
    let mut candles = Vec::with_capacity(wire.candles.0.len());
    for payload in wire.candles.0 {
        let (candle, stamp) = partition
            .decode_payload(payload)
            .map_err(|_| RecordedError::Corrupt)?;
        if stamp.sequence.get() != record.sequence
            || stamp.source_sequence.is_some()
            || stamp.revision != 0
            || stamp.available_at.is_some()
        {
            return Err(RecordedError::Corrupt);
        }
        candles.push(candle);
    }
    let page = HistoryPage {
        series: request.series.clone(),
        scope: request.scope.clone(),
        requested: request.range,
        cursor,
        end,
        candles,
    };
    if encode_page(request, &partition, stream, &page, record.sequence)? != *record {
        return Err(RecordedError::Corrupt);
    }
    Ok(page)
}

#[derive(Serialize)]
struct CheckpointWire<'a> {
    schema: u32,
    namespace: &'a str,
    consumer: &'a str,
    generation: u64,
    stream: &'a str,
    range: [i64; 2],
    schedule: Bounded<[i64; 2], MAX_SLOTS>,
    cursor: u64,
}
fn checkpoint_state(
    key: &ProjectionKey,
    request: &HistoryRequest,
    cursor: u64,
) -> Result<Vec<u8>, RecordedError> {
    bounded_encode(&CheckpointWire {
        schema: 1,
        namespace: &key.namespace,
        consumer: &key.consumer_id,
        generation: key.config_generation,
        stream: &key.stream,
        range: range(request.range),
        schedule: schedule(request),
        cursor,
    })
}

fn bounded_encode(value: &impl Serialize) -> Result<Vec<u8>, RecordedError> {
    struct Limited(Vec<u8>);
    impl io::Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_BYTES.saturating_sub(self.0.len()) {
                return Err(io::Error::other("encoded page limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut out = Limited(Vec::new());
    serde_json::to_writer(&mut out, value)
        .map_err(|_| RecordedError::Evidence(CoverageError::LimitsExceeded))?;
    Ok(out.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(value: &str) -> Label {
        Label::new(value).unwrap()
    }
    fn request() -> HistoryRequest {
        let mut series = SeriesId::stock("MOEX", "TQBR", "SBER", "source").unwrap();
        series.shape.calendar = Some(Versioned {
            id: label("calendar"),
            version: 3,
        });
        series.shape.price_unit = PriceUnit::Currency(label("RUB"));
        series.shape.quantity_unit = QuantityUnit::Shares;
        series.shape.adjustment = Adjustment::Raw;
        series.shape.resolution = Resolution::Seconds(60.try_into().unwrap());
        HistoryRequest::new(
            series,
            StreamScope {
                connection: label("source"),
                stream: label("bars"),
                epoch: 1,
                mapping_version: 1,
            },
            TimeRange::new(0, 120).unwrap(),
            vec![
                TimeRange::new(0, 60).unwrap(),
                TimeRange::new(60, 120).unwrap(),
            ],
        )
        .unwrap()
    }

    #[test]
    fn page_wire_pins_schedule_partition_generation_and_exact_candle() {
        let req = request();
        let namespace = label("ns");
        let normalization = NonZeroU32::new(1).unwrap();
        let candle = Candle {
            slot: req.slots[0],
            values: Ohlcv {
                open: "1".parse().unwrap(),
                high: "2".parse().unwrap(),
                low: "1".parse().unwrap(),
                close: "2".parse().unwrap(),
                volume: "3".parse().unwrap(),
            },
            finality: Finality::Final,
            provenance: Provenance {
                scope: req.scope.clone(),
                native_id: label("native"),
                native_revision: Some(u64::MAX),
                observed_at: 123,
                source_time: Some(0),
                source_end: Some(60),
                freshness: Freshness::Delayed { seconds: 900 },
            },
        };
        let page = HistoryPage {
            series: req.series.clone(),
            scope: req.scope.clone(),
            requested: req.range,
            cursor: None,
            end: PageEnd::Next(label("next")),
            candles: vec![candle],
        };
        let partition = CandlePartition::new(&req, &namespace, normalization).unwrap();
        let record = encode_page(&req, &partition, "generation-1", &page, 1).unwrap();
        assert_eq!(
            decode_page(&req, &namespace, normalization, "generation-1", &record).unwrap(),
            page
        );
        assert!(decode_page(&req, &namespace, normalization, "generation-2", &record).is_err());
        assert!(decode_page(
            &req,
            &label("other"),
            normalization,
            "generation-1",
            &record
        )
        .is_err());
        let mut changed = req.clone();
        changed.slots.pop();
        assert!(decode_page(&changed, &namespace, normalization, "generation-1", &record).is_err());
        let mut corrupt = record.clone();
        corrupt.payload.insert(1, b' ');
        assert!(decode_page(&req, &namespace, normalization, "generation-1", &corrupt).is_err());
        let mut corrupt = record.clone();
        let json = String::from_utf8(corrupt.payload).unwrap();
        assert!(json.contains(r#""sequence":1"#));
        corrupt.payload = json
            .replace(r#""sequence":1"#, r#""sequence":2"#)
            .into_bytes();
        assert!(decode_page(&req, &namespace, normalization, "generation-1", &corrupt).is_err());

        let stamp = Acceptance {
            sequence: NonZeroU64::new(1).unwrap(),
            source_sequence: None,
            revision: 0,
            available_at: None,
        };
        for id in ["x".repeat(32_000), r#"\""#.repeat(32_000)] {
            let mut candle = page.candles[0].clone();
            candle.provenance.native_id = label(&id);
            let payload = partition.to_payload(req.series(), &candle, stamp).unwrap();
            assert_eq!(
                payload.check_size().is_ok(),
                serde_json::to_vec(&payload).unwrap().len() <= 64 * 1024
            );
        }
    }

    #[test]
    fn bounded_lists_reject_one_past_limit() {
        let json = format!("[{}]", vec!["0"; MAX_ROWS + 1].join(","));
        assert!(serde_json::from_str::<Bounded<u8, MAX_ROWS>>(&json).is_err());
    }
}
