//! Durable arrivals for one attested history-to-current window.
use super::*;
use crate::journal::MAX_PAYLOAD;
use crate::recovery::{
    BarrierError, BarrierPosition, BufferedCandle, CandleLedger, Handoff, HandoffError,
    HandoffQuality,
};

const MAX_ARRIVALS: usize = 4096;
const MAX_ARRIVAL_BYTES: usize = 8 * 1024 * 1024;
const SCAN_ROWS: usize = 128;
const MAX_GROUP: usize = 16;

/// Operational state of the most recently requested cut, not a live-feed claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentStatus {
    Recovering,
    Verified { through: u64 },
    Backpressure { sequence: Option<u64> },
    Degraded { missing: Option<u64> },
}

#[derive(Debug)]
pub enum CurrentRefreshError {
    Regressed {
        requested: u64,
        minimum: u64,
    },
    Pending {
        sequence: u64,
    },
    Recorded(RecordedError),
    /// The group is empty, oversized, duplicates a partition, or mixes history identities.
    InvalidGroup {
        reason: &'static str,
    },
}

impl fmt::Display for CurrentRefreshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for CurrentRefreshError {}

/// One history owner and its durable arrival stream.
///
/// The caller must be the sole writer of both streams, and attest that the
/// provider documents contiguous sequence semantics and `covered_through`
/// describes this exact history cut. This type does not verify that attestation.
pub struct RecordedCatchUp<'a> {
    history: RecordedBackfill<'a>,
    tail: &'a HistoryRequest,
    partition: CandlePartition<'a>,
    stream: String,
    covered_through: u64,
    arrivals: usize,
    bytes: usize,
    blocked: bool,
    status: CurrentStatus,
    minimum: u64,
    pending: BTreeSet<u64>,
    published: Option<(BarrierPosition, CandleLedger)>,
}

#[derive(Serialize)]
struct Header<'a> {
    schema: u32,
    history_stream: &'a str,
    current_stream: &'a str,
    history_range: [i64; 2],
    history_slots: Bounded<[i64; 2], MAX_SLOTS>,
    tail_range: [i64; 2],
    tail_slots: Bounded<[i64; 2], MAX_SLOTS>,
    covered_through: u64,
}

impl<'a> RecordedBackfill<'a> {
    /// Begin or reopen the single current window associated with this history.
    pub fn follow(
        self,
        tail: &'a HistoryRequest,
        covered_through: u64,
    ) -> Result<RecordedCatchUp<'a>, RecordedError> {
        if self.blocked {
            return Err(RecordedError::ReopenRequired);
        }
        let history = self.job.request();
        if history.series() != tail.series() || history.scope() != tail.scope() {
            return Err(RecordedError::Handoff(HandoffError::WrongPartition));
        }
        if tail.slots().len() > MAX_SLOTS {
            return Err(CoverageError::LimitsExceeded.into());
        }
        if self.journal.cursor(&self.key.stream)? != self.job.ingested_cursor() as u64 {
            return Err(RecordedError::Corrupt);
        }
        let namespace = Label::new(&self.key.namespace).map_err(|_| RecordedError::Corrupt)?;
        let partition = CandlePartition::new(tail, &namespace, self.normalization)
            .map_err(|_| RecordedError::Corrupt)?;
        let stream = format!("recorded-current/1/{}", self.key.stream);
        if stream.len() > 8192 {
            return Err(CoverageError::LimitsExceeded.into());
        }
        let header = Record {
            sequence: 1,
            timestamp: history.range().start(),
            revision: 0,
            payload: bounded_encode(&Header {
                schema: 1,
                history_stream: &self.key.stream,
                current_stream: &stream,
                history_range: range(history.range()),
                history_slots: schedule(history),
                tail_range: range(tail.range()),
                tail_slots: schedule(tail),
                covered_through,
            })?,
        };
        let journal = self.journal;
        let mut head = journal.cursor(&stream)?;
        if head == 0 {
            journal.append(&stream, std::slice::from_ref(&header))?;
            head = journal.cursor(&stream)?;
        }
        if head == 0 || head > MAX_ARRIVALS as u64 + 1 || read_one(journal, &stream, 0)? != header {
            return Err(RecordedError::Corrupt);
        }
        let mut bytes = 0usize;
        scan(journal, &stream, 1, head, SCAN_ROWS, |record| {
            bytes = add_bytes(bytes, record.payload.len())?;
            decode(&partition, tail.series(), record)?;
            Ok(())
        })?;
        if journal.cursor(&stream)? != head || !journal.read(&stream, head, 1)?.is_empty() {
            return Err(RecordedError::Corrupt);
        }
        Ok(RecordedCatchUp {
            history: self,
            tail,
            partition,
            stream,
            covered_through,
            arrivals: (head - 1) as usize,
            bytes,
            blocked: false,
            status: CurrentStatus::Recovering,
            minimum: covered_through,
            pending: BTreeSet::new(),
            published: None,
        })
    }
}

impl RecordedCatchUp<'_> {
    pub fn len(&self) -> usize {
        self.arrivals
    }

    pub fn is_empty(&self) -> bool {
        self.arrivals == 0
    }

    pub fn history(&self) -> &Backfill {
        self.history.job()
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub fn status(&self) -> CurrentStatus {
        self.status
    }

    /// The last verified publication remains available even when degraded.
    pub fn published(&self) -> Option<(BarrierPosition, &CandleLedger)> {
        self.published
            .as_ref()
            .map(|(position, ledger)| (*position, ledger))
    }

    /// Verify and publish a monotone requested cut. Reopen starts unverified.
    pub fn refresh(&mut self, through: u64) -> Result<(), CurrentRefreshError> {
        self.check_minimum(through)?;
        self.demand(through);
        let publication = self.verify(through)?;
        self.publish(through, publication);
        Ok(())
    }

    /// Verify a bounded vector of independent documented heads before publishing any.
    ///
    /// Errors identify the failing input index (zero for an empty or oversized group).
    /// Invalid or regressed groups do not change any demand. Once accepted, every
    /// demand advances even if verification fails before reaching that member.
    /// Demands are in memory: after reopening, the caller must resupply every
    /// required head, including any previously unsuccessful demand.
    pub fn refresh_group(
        cuts: &mut [(&mut Self, u64)],
    ) -> Result<(), (usize, CurrentRefreshError)> {
        if cuts.is_empty() || cuts.len() > MAX_GROUP {
            return Err((
                0,
                CurrentRefreshError::InvalidGroup {
                    reason: "group must contain 1..=16 partitions",
                },
            ));
        }
        for (index, (owner, through)) in cuts.iter().enumerate() {
            let first = &cuts[0].0.history;
            let history = &owner.history;
            if history.key.namespace != first.key.namespace
                || history.key.config_generation != first.key.config_generation
                || history.normalization != first.normalization
            {
                return Err((
                    index,
                    CurrentRefreshError::InvalidGroup {
                        reason: "incompatible namespace, generation or normalization",
                    },
                ));
            }
            if cuts[..index].iter().any(|(other, _)| {
                let a = owner.history.job.request();
                let b = other.history.job.request();
                a.series() == b.series() && a.scope() == b.scope()
            }) {
                return Err((
                    index,
                    CurrentRefreshError::InvalidGroup {
                        reason: "duplicate partition",
                    },
                ));
            }
            owner
                .check_minimum(*through)
                .map_err(|error| (index, error))?;
        }
        for (owner, through) in cuts.iter_mut() {
            owner.demand(*through);
        }
        let mut staged: [Option<(BarrierPosition, CandleLedger)>; MAX_GROUP] =
            std::array::from_fn(|_| None);
        for (index, (owner, through)) in cuts.iter_mut().enumerate() {
            staged[index] = Some(owner.verify(*through).map_err(|error| (index, error))?);
        }
        for (index, (owner, through)) in cuts.iter_mut().enumerate() {
            owner.publish(
                *through,
                staged[index].take().expect("verified group member"),
            );
        }
        Ok(())
    }

    fn check_minimum(&self, through: u64) -> Result<(), CurrentRefreshError> {
        if through < self.minimum {
            return Err(CurrentRefreshError::Regressed {
                requested: through,
                minimum: self.minimum,
            });
        }
        Ok(())
    }

    fn demand(&mut self, through: u64) {
        self.minimum = through;
        if self
            .published
            .as_ref()
            .is_none_or(|(position, _)| through > position.through)
        {
            self.stale();
        }
    }

    fn verify(
        &mut self,
        through: u64,
    ) -> Result<(BarrierPosition, CandleLedger), CurrentRefreshError> {
        let (ledger, quality) = match self.snapshot(through) {
            Ok(value) => value,
            Err(error) => {
                if matches!(
                    error,
                    RecordedError::Handoff(HandoffError::UnverifiedBackfill)
                ) && matches!(self.status, CurrentStatus::Recovering)
                {
                    return Err(CurrentRefreshError::Recorded(error));
                }
                self.mark_error(&error, None);
                return Err(CurrentRefreshError::Recorded(error));
            }
        };
        if let Some(&sequence) = self.pending.first() {
            self.status = CurrentStatus::Degraded { missing: None };
            return Err(CurrentRefreshError::Pending { sequence });
        }
        let HandoffQuality::VerifiedBarrier(position) = quality else {
            unreachable!("snapshot uses documented barrier")
        };
        Ok((position, ledger))
    }

    fn publish(&mut self, through: u64, publication: (BarrierPosition, CandleLedger)) {
        self.published = Some(publication);
        self.status = CurrentStatus::Verified { through };
    }

    fn mark_error(&mut self, error: &RecordedError, sequence: Option<u64>) {
        if let RecordedError::Handoff(HandoffError::Barrier(BarrierError::SequenceGap {
            missing,
            ..
        })) = error
        {
            self.status = CurrentStatus::Degraded {
                missing: Some(*missing),
            };
        } else if matches!(error, RecordedError::Journal(JournalError::QueueFull)) {
            if !matches!(self.status, CurrentStatus::Degraded { .. }) {
                self.status = CurrentStatus::Backpressure { sequence };
            }
        } else if !matches!(self.status, CurrentStatus::Degraded { .. }) {
            self.status = CurrentStatus::Degraded { missing: None };
        }
    }

    fn stale(&mut self) {
        if matches!(self.status, CurrentStatus::Verified { .. }) {
            self.status = CurrentStatus::Recovering;
        }
    }

    fn ready(&self) -> Result<(), RecordedError> {
        if self.blocked || self.history.blocked {
            Err(RecordedError::ReopenRequired)
        } else {
            Ok(())
        }
    }

    fn check_heads(&mut self) -> Result<(), RecordedError> {
        self.ready()?;
        let journal = self.history.journal;
        if journal.cursor(&self.stream)? != self.arrivals as u64 + 1
            || journal.cursor(&self.history.key.stream)?
                != self.history.job.ingested_cursor() as u64
        {
            self.blocked = true;
            return Err(RecordedError::Corrupt);
        }
        Ok(())
    }

    pub fn ingest(&mut self, page: HistoryPage) -> Result<bool, RecordedError> {
        let result = self.check_heads().and_then(|()| self.history.ingest(page));
        match &result {
            Ok(true) => self.stale(),
            Err(error) => self.mark_error(error, None),
            Ok(false) => {}
        }
        result
    }

    pub fn apply(&mut self) -> Result<bool, RecordedError> {
        let result = self.check_heads().and_then(|()| self.history.apply());
        match &result {
            Ok(true) => self.stale(),
            Err(error) => self.mark_error(error, None),
            Ok(false) => {}
        }
        result
    }

    /// Append the original arrival in delivery order, including duplicates.
    pub fn push(&mut self, series: &SeriesId, event: &BufferedCandle) -> Result<(), RecordedError> {
        let result = self.push_inner(series, event);
        match &result {
            Ok(()) => {
                self.pending.remove(&event.sequence);
                self.stale();
            }
            Err(error) => {
                self.minimum = self.minimum.max(event.sequence);
                if self.pending.len() == MAX_ARRIVALS && !self.pending.contains(&event.sequence) {
                    self.blocked = true;
                    self.status = CurrentStatus::Degraded { missing: None };
                } else {
                    self.pending.insert(event.sequence);
                    self.mark_error(error, Some(event.sequence));
                }
            }
        }
        result
    }

    fn push_inner(
        &mut self,
        series: &SeriesId,
        event: &BufferedCandle,
    ) -> Result<(), RecordedError> {
        self.ready()?;
        if self.arrivals == MAX_ARRIVALS {
            return Err(CoverageError::LimitsExceeded.into());
        }
        let sequence = self.arrivals as u64 + 2;
        let stamp = Acceptance {
            sequence: NonZeroU64::new(sequence).expect("bounded positive sequence"),
            source_sequence: Some(event.sequence),
            revision: 1,
            available_at: None,
        };
        let record = self
            .partition
            .encode(series, &event.candle, stamp)
            .map_err(|_| RecordedError::Corrupt)?
            .record;
        let bytes = add_bytes(self.bytes, record.payload.len())?;
        self.check_heads()?;
        append_confirmed(
            self.history.journal,
            &self.stream,
            record,
            &mut self.blocked,
        )?;
        self.arrivals += 1;
        self.bytes = bytes;
        self.blocked = false;
        Ok(())
    }

    /// Reconstruct privately; later arrivals remain durable and are not drained.
    pub fn snapshot(&self, through: u64) -> Result<(CandleLedger, HandoffQuality), RecordedError> {
        self.ready()?;
        let job = self.history.job();
        if job.applied_cursor() != job.ingested_cursor() || !job.complete() {
            return Err(RecordedError::Handoff(HandoffError::UnverifiedBackfill));
        }
        let journal = self.history.journal;
        let head = self.arrivals as u64 + 1;
        if journal.cursor(&self.stream)? != head
            || journal.cursor(&self.history.key.stream)? != job.ingested_cursor() as u64
        {
            return Err(RecordedError::Corrupt);
        }
        let mut buffer = Vec::new();
        let mut bytes = 0;
        scan(journal, &self.stream, 1, head, SCAN_ROWS, |record| {
            bytes = add_bytes(bytes, record.payload.len())?;
            let event = decode(&self.partition, self.tail.series(), record)?;
            if event.sequence > self.covered_through && event.sequence <= through {
                buffer.push(event);
            }
            Ok(())
        })?;
        if bytes != self.bytes
            || journal.cursor(&self.stream)? != head
            || journal.cursor(&self.history.key.stream)? != job.ingested_cursor() as u64
            || !journal.read(&self.stream, head, 1)?.is_empty()
        {
            return Err(RecordedError::Corrupt);
        }
        let mut ledger = CandleLedger::new(
            job.request().series().clone(),
            job.request().scope().clone(),
        );
        let quality = ledger
            .handoff(
                job,
                Handoff::DocumentedBarrier {
                    scope: self.tail.scope(),
                    position: BarrierPosition {
                        covered_through: self.covered_through,
                        through,
                    },
                    buffer: &buffer,
                },
            )
            .map_err(RecordedError::Handoff)?;
        Ok((ledger, quality))
    }
}

fn read_one(
    journal: &dyn RecoveryJournal,
    stream: &str,
    after: u64,
) -> Result<Record, RecordedError> {
    let mut records = journal.read(stream, after, 1)?;
    if records.len() != 1 || records[0].sequence != after + 1 {
        return Err(RecordedError::Corrupt);
    }
    Ok(records.remove(0))
}

fn add_bytes(bytes: usize, added: usize) -> Result<usize, RecordedError> {
    bytes
        .checked_add(added)
        .filter(|&n| n <= MAX_ARRIVAL_BYTES)
        .ok_or_else(|| CoverageError::LimitsExceeded.into())
}

fn decode(
    partition: &CandlePartition<'_>,
    series: &SeriesId,
    record: &Record,
) -> Result<BufferedCandle, RecordedError> {
    if record.payload.len() > MAX_PAYLOAD {
        return Err(RecordedError::Corrupt);
    }
    let payload: Payload =
        serde_json::from_slice(&record.payload).map_err(|_| RecordedError::Corrupt)?;
    let (candle, stamp) = partition
        .decode_payload(payload)
        .map_err(|_| RecordedError::Corrupt)?;
    let sequence = stamp.source_sequence.ok_or(RecordedError::Corrupt)?;
    if stamp.sequence.get() != record.sequence
        || stamp.revision != 1
        || stamp.available_at.is_some()
        || partition
            .encode(series, &candle, stamp)
            .map_err(|_| RecordedError::Corrupt)?
            .record
            != *record
    {
        return Err(RecordedError::Corrupt);
    }
    Ok(BufferedCandle { candle, sequence })
}
