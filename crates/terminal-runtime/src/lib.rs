//! A single sequencer per journal partition. Only committed records can advance
//! the read model. Historical corrections rebuild from the retained seed.
pub mod agent;
mod alerts;
pub mod analyst;
pub use terminal_analytics::{ferro::analyze_reviewed_v1, Error as ReviewError};
pub mod declarative;
pub mod forecast;
pub mod forming;
pub mod inference;
pub mod input;
pub mod intrabar;
#[cfg(test)]
mod isolation;
#[cfg(test)]
mod journal_fixture;
pub mod loads;
pub mod news;
mod persistence;
pub mod positioning;
pub mod preset;
#[cfg(test)]
#[path = "../../../TESTS/support/pressure_journal.rs"]
pub mod pressure_journal;
mod recovery;
pub mod risk;
mod subscriptions;
pub mod widgets;

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, sync::Arc};
pub use subscriptions::{Reader, Subscription};
use terminal_application::{
    journal::{JournalEntry, JournalError, OutboxMessage, ProjectionKey, Record, RecoveryJournal},
    snapshot::{AnalysisQueries, AnalysisSubscriptions, Binding, Quality, Snapshot},
};
use terminal_domain::{
    identity::SeriesId,
    multiscale::{validate_periods, TimedBar, MAX_INPUT_BARS},
    validate_daily_bars, Bar,
};
use terminal_graph::{Admission, BoundIdentity, CandlePlan, EvaluationId, Interval, Mode};

pub const BATCH: usize = 128;
const MAX_PLANS: usize = 32 * 1024 * 1024;
const MAX_RECORD_BYTES: usize = 4096;

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    Conflict(String),
    Capacity(&'static str),
    /// The daily input was not accepted because the journal queue was full.
    Backpressure,
    Storage(String),
    Computation(String),
    Closed,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

fn storage(e: impl fmt::Display) -> Error {
    Error::Storage(e.to_string())
}
fn computation(e: impl fmt::Display) -> Error {
    Error::Computation(e.to_string())
}

// Only trusted in-process graph calls are isolated; aborts and native crashes
// cannot be recovered with unwind catching.
fn graph_call<T, E: fmt::Display>(f: impl FnOnce() -> Result<T, E>) -> Result<T, Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(|_| Error::Computation("graph computation panicked".into()))?
        .map_err(computation)
}

fn plan_budget(owner_budget: usize) -> usize {
    // Keep room for a second plan during committed replay and correction.
    (owner_budget / 2).min(MAX_PLANS)
}

fn vec_bytes<T>(buffer: &Vec<T>) -> Option<usize> {
    buffer.capacity().checked_mul(size_of::<T>())
}

fn snapshot_bytes(snapshot: &Snapshot) -> Option<usize> {
    let Snapshot {
        binding:
            Binding {
                namespace,
                instance,
                instrument,
                series,
                timeframe,
            },
        as_of,
        ema,
        seq: _,
        config_revision: _,
        available_at: _,
        quality: _,
        close: _,
        atr: _,
        rsi: _,
    } = snapshot;
    let payload = size_of::<Snapshot>().checked_add(vec_bytes(ema)?)?;
    [namespace, instance, instrument, series, timeframe, as_of]
        .into_iter()
        .try_fold(payload, |total, text| total.checked_add(text.capacity()))
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub binding: Binding,
    pub revision: u64,
    pub periods: Vec<i32>,
    pub quality: Quality,
    /// Owner activation budget for the plans, replay history and current snapshot.
    pub budget: usize,
}

#[derive(Clone, Debug)]
pub struct ClosedBar {
    pub bar: Bar,
    pub revision: u32,
    /// Time of first availability in this run; not the historical candle time.
    pub available_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum Event {
    CandleClosed {
        date: String,
        open: i64,
        high: i64,
        low: i64,
        close: i64,
        volume: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detected_at: Option<i64>,
    },
    ConfigActivated {
        revision: u64,
        periods: Vec<i32>,
    },
}

impl Event {
    fn encode(&self) -> Result<Vec<u8>, Error> {
        serde_json::to_vec(self).map_err(|_| Error::Invalid("event encoding"))
    }
}

#[derive(Clone, Copy)]
struct BarMetadata {
    revision: u32,
    sequence: u64,
}

struct State {
    seq: u64,
    available_at: i64,
    revision: u64,
    previous: Option<Vec<i32>>,
    periods: Vec<i32>,
    bars: Vec<TimedBar>,
    metadata: Vec<BarMetadata>,
    plan: CandlePlan,
    binding: Binding,
    series: Option<SeriesId>,
}

impl State {
    fn compile(
        binding: &Binding,
        series: Option<&SeriesId>,
        periods: &[i32],
        revision: u64,
        budget: usize,
    ) -> Result<CandlePlan, Error> {
        graph_call(|| match series {
            Some(series) => CandlePlan::for_daily_series(
                periods,
                budget,
                revision,
                BoundIdentity {
                    namespace: &binding.namespace,
                    instance: &binding.instance,
                },
                series,
            ),
            None => CandlePlan::for_frame(periods, budget, Interval::Day, revision),
        })
    }

    fn new(profile: &Profile, series: Option<&SeriesId>) -> Result<Self, Error> {
        let periods = &profile.periods;
        validate_periods(periods).map_err(computation)?;
        let plan = Self::compile(
            &profile.binding,
            series,
            periods,
            profile.revision,
            plan_budget(profile.budget),
        )?;
        Ok(Self {
            seq: 0,
            available_at: i64::MIN,
            revision: profile.revision,
            periods: periods.clone(),
            previous: None,
            bars: vec![],
            metadata: vec![],
            plan,
            binding: profile.binding.clone(),
            series: series.cloned(),
        })
    }

    fn replay_bytes(&self) -> Option<usize> {
        let vectors = vec_bytes(&self.bars)?.checked_add(vec_bytes(&self.metadata)?)?;
        self.bars.iter().try_fold(vectors, |total, bar| {
            total.checked_add(bar.bar.date.capacity())
        })
    }

    fn prepare(
        &self,
        periods: &[i32],
        revision: u64,
        candidate_budget: usize,
    ) -> Result<CandlePlan, Error> {
        validate_periods(periods).map_err(computation)?;
        let mut candidate = Self::compile(
            &self.binding,
            self.series.as_ref(),
            periods,
            revision,
            candidate_budget,
        )?;
        for (i, (bar, metadata)) in self.bars.iter().zip(&self.metadata).enumerate() {
            let id = graph_call(|| {
                candidate.step_record(
                    i as u64 + 1,
                    metadata.sequence,
                    metadata.revision,
                    bar.bar.close,
                    Mode::Replay,
                )
            })?;
            if id.generation != revision || id.sequence != metadata.sequence {
                return Err(Error::Invalid("graph evaluation identity"));
            }
        }
        Ok(candidate)
    }

    fn lookup(&self, date: &str) -> Result<usize, usize> {
        self.bars
            .binary_search_by(|b| b.bar.date.as_str().cmp(date))
    }

    fn apply(
        &mut self,
        entry: &JournalEntry,
        budget: usize,
        mode: Mode,
    ) -> Result<Option<alerts::Crossing>, Error> {
        let record = &entry.record;
        let available = persistence::availability(entry)?;
        if self.seq.checked_add(1) != Some(record.sequence)
            || available < self.available_at
            || record.payload.len() > MAX_RECORD_BYTES
        {
            return Err(Error::Invalid("journal continuity"));
        }
        let event =
            serde_json::from_slice(&record.payload).map_err(|_| Error::Invalid("event schema"))?;
        let mut crossing = None;
        match event {
            Event::CandleClosed {
                date,
                open,
                high,
                low,
                close,
                volume,
                detected_at,
            } => {
                if persistence::day_key(&date)? != record.timestamp {
                    return Err(Error::Invalid("journal date"));
                }
                let bar = Bar {
                    date,
                    open,
                    high,
                    low,
                    close,
                    volume,
                };
                validate_daily_bars(std::slice::from_ref(&bar)).map_err(computation)?;
                let pos = self.lookup(&bar.date);
                let previous = if detected_at.is_some() {
                    if pos != Err(self.bars.len()) {
                        return Err(Error::Invalid(
                            "observed close must advance the daily series",
                        ));
                    }
                    self.bars.last().and_then(|last| {
                        alerts::ema21_side(&self.periods, self.plan.values(), last.bar.close)
                    })
                } else {
                    None
                };
                let timed = TimedBar { bar, minute: 0 };
                let mut replay = true;
                match pos {
                    Ok(i) if record.revision > self.metadata[i].revision => {
                        self.bars[i] = timed;
                        self.metadata[i] = BarMetadata {
                            revision: record.revision,
                            sequence: record.sequence,
                        };
                    }
                    Ok(_) => return Err(Error::Invalid("non-advancing correction")),
                    Err(i) => {
                        if self.bars.len() >= MAX_INPUT_BARS {
                            return Err(Error::Capacity("history"));
                        }
                        replay = i != self.bars.len();
                        self.bars.insert(i, timed);
                        self.metadata.insert(
                            i,
                            BarMetadata {
                                revision: record.revision,
                                sequence: record.sequence,
                            },
                        );
                    }
                }
                if replay {
                    self.plan = self.prepare(&self.periods, self.revision, plan_budget(budget))?;
                } else {
                    let evaluation = graph_call(|| {
                        self.plan.step_record(
                            self.bars.len() as u64,
                            record.sequence,
                            record.revision,
                            close,
                            mode,
                        )
                    })?;
                    if evaluation.generation != self.revision
                        || evaluation.sequence != record.sequence
                    {
                        return Err(Error::Invalid("graph evaluation identity"));
                    }
                    let values = self.plan.values();
                    if let Some(detected_at) = detected_at {
                        crossing = alerts::Crossing::detect(
                            evaluation,
                            &self.bars[self.bars.len() - 1].bar.date,
                            detected_at,
                            previous,
                            alerts::ema21_side(&self.periods, values, close),
                        );
                    }
                }
            }
            Event::ConfigActivated { revision, periods } => {
                if self.revision.checked_add(1) != Some(revision) {
                    return Err(Error::Invalid("configuration generation"));
                }
                let plan = self.prepare(&periods, revision, plan_budget(budget))?;
                self.activate(plan, periods, revision);
            }
        }
        self.seq = record.sequence;
        self.available_at = available;
        Ok(crossing)
    }

    fn activate(&mut self, plan: CandlePlan, periods: Vec<i32>, revision: u64) {
        self.plan = plan;
        self.previous = Some(std::mem::replace(&mut self.periods, periods));
        self.revision = revision;
    }

    fn snapshot(&self, profile: &Profile) -> Result<Option<Snapshot>, Error> {
        let Some(last) = self.bars.last() else {
            return Ok(None);
        };
        let (atr, rsi) =
            terminal_analytics::ferro::snapshot_indicators(&self.bars).map_err(computation)?;
        Ok(Some(Snapshot {
            binding: profile.binding.clone(),
            seq: self.seq,
            config_revision: self.revision,
            quality: profile.quality,
            as_of: last.bar.date.clone(),
            available_at: self.available_at,
            close: last.bar.close,
            ema: self
                .periods
                .iter()
                .copied()
                .zip(self.plan.values().iter().copied())
                .collect(),
            atr,
            rsi,
        }))
    }
}

pub struct Runtime<J> {
    journal: J,
    key: ProjectionKey,
    alert_prefix: String,
    applied: u64,
    // The mutable state can be ahead of the checkpoint after a failed commit.
    // These scalar read-model values advance only with the committed cursor.
    committed_rows: usize,
    committed_revision: u64,
    profile: Profile,
    state: State,
    channel: subscriptions::Publisher,
    recovery_required: bool,
}

fn replay<J: RecoveryJournal>(
    journal: &J,
    profile: &Profile,
    series: Option<&SeriesId>,
    key: &ProjectionKey,
    through: u64,
    mut crossings: Option<&mut Vec<alerts::Crossing>>,
) -> Result<(State, u64), Error> {
    let mut restored = persistence::restore(journal, profile, series, key, through)?;
    let mut page = Vec::with_capacity(BATCH);
    while restored.state.seq < through {
        let n = (through - restored.state.seq).min(BATCH as u64) as usize;
        journal
            .read_events_into(&key.stream, restored.state.seq, n, &mut page)
            .map_err(storage)?;
        if page.is_empty() || page.len() > n {
            return Err(Error::Invalid("missing journal page"));
        }
        for record in &page {
            if let Some(crossing) = restored.state.apply(record, profile.budget, Mode::Replay)? {
                if record.record.sequence > restored.suppress_through {
                    if let Some(crossings) = &mut crossings {
                        crossings.push(crossing);
                    }
                }
            }
        }
    }
    Ok((restored.state, restored.applied))
}

impl<J: RecoveryJournal> Runtime<J> {
    pub fn open(journal: J, profile: Profile) -> Result<Self, Error> {
        if profile.binding.series.starts_with("series/1/") {
            return Err(Error::Invalid("canonical series requires open_bound"));
        }
        Self::open_inner(journal, profile, None)
    }

    /// Open a series whose catalog and calendar were already confirmed by the caller.
    pub fn open_bound(journal: J, profile: Profile, series: SeriesId) -> Result<Self, Error> {
        if !CandlePlan::accepts_daily_series(&series)
            || profile.binding.series != series.key()
            || profile.binding.instrument != series.shape.instrument.code.as_str()
        {
            return Err(Error::Invalid("series binding"));
        }
        Self::open_inner(journal, profile, Some(series))
    }

    fn open_inner(journal: J, profile: Profile, series: Option<SeriesId>) -> Result<Self, Error> {
        let b = &profile.binding;
        if b.timeframe != "d1" || profile.revision == 0 {
            return Err(Error::Invalid("daily profile"));
        }
        let mut stream = format!("candles.v1:{:?}:{}", profile.quality, profile.revision);
        for field in [
            &b.namespace,
            &b.instance,
            &b.instrument,
            &b.series,
            &b.timeframe,
        ] {
            if field.trim().is_empty() || field.len() > 1024 || field.chars().any(char::is_control)
            {
                return Err(Error::Invalid("binding"));
            }
            stream.push_str(&format!(":{}:{field}", field.len()));
        }
        let end = journal.cursor(&stream).map_err(storage)?;
        let key = ProjectionKey {
            namespace: alerts::namespace(&stream),
            consumer_id: format!("daily.v{}", terminal_application::snapshot::GRAPH_VERSION),
            config_generation: profile.revision,
            stream,
        };
        let mut crossings = Vec::new();
        let (state, applied) = replay(
            &journal,
            &profile,
            series.as_ref(),
            &key,
            end,
            Some(&mut crossings),
        )?;
        let mut runtime = Self {
            journal,
            alert_prefix: alerts::id_prefix(&key.stream),
            key,
            applied,
            committed_rows: 0,
            committed_revision: profile.revision,
            profile,
            state,
            channel: subscriptions::Publisher::default(),
            recovery_required: false,
        };
        runtime.publish(&crossings)?;
        Ok(runtime)
    }

    pub fn reader(&self) -> Reader {
        self.channel.reader()
    }
    pub fn revision(&self) -> u64 {
        self.committed_revision
    }
    pub fn bar_count(&self) -> usize {
        self.committed_rows
    }

    /// Evaluation of the current committed graph for a retained date.
    pub fn evaluation(&self, date: &str) -> Result<Option<(&str, EvaluationId)>, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        Ok(self.state.lookup(date).ok().map(|i| {
            (
                &*self.key.stream,
                EvaluationId {
                    generation: self.state.revision,
                    sequence: self.state.metadata[i].sequence,
                },
            )
        }))
    }

    /// Oldest pending notifications for this exact input stream.
    pub fn pending_alerts(&self, limit: usize) -> Result<Vec<OutboxMessage>, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        self.journal
            .pending_outbox(&self.key.namespace, limit)
            .map_err(storage)
    }

    pub fn historical(&self, through: u64) -> Result<Option<Snapshot>, Error> {
        if through > self.applied {
            return Err(Error::Invalid("future cursor"));
        }
        if through == self.applied {
            return Ok(self.channel.snapshot().as_deref().cloned());
        }
        replay(
            &self.journal,
            &self.profile,
            self.state.series.as_ref(),
            &self.key,
            through,
            None,
        )?
        .0
        .snapshot(&self.profile)
    }

    /// For an unversioned history source, changes receive local observation
    /// revisions. Re-reading the same range does not manufacture new events.
    pub fn reconcile(&mut self, bars: &[Bar], received_at: i64) -> Result<usize, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        if bars.len() > BATCH {
            return Err(Error::Capacity("input batch"));
        }
        validate_daily_bars(bars).map_err(computation)?;
        let mut changes = Vec::with_capacity(bars.len());
        for bar in bars {
            let revision = match self.state.lookup(&bar.date) {
                Ok(i) if &self.state.bars[i].bar == bar => continue,
                Ok(i) => self.state.metadata[i]
                    .revision
                    .checked_add(1)
                    .ok_or(Error::Capacity("observation revision"))?,
                Err(_) => 1,
            };
            changes.push(ClosedBar {
                bar: bar.clone(),
                revision,
                available_at: received_at,
            });
        }
        self.ingest(&changes)
    }

    /// The caller retains the complete input on backpressure. Once a durable
    /// append succeeds, only journal replay may fill an interrupted projection.
    pub fn ingest(&mut self, input: &[ClosedBar]) -> Result<usize, Error> {
        self.ingest_candles(input, None)
    }

    /// Accept an explicitly observed new daily close. `detected_at` is Unix
    /// milliseconds and is independent of the candle date and availability.
    /// An exact candle/revision retry is a no-op; corrections and backdated
    /// inserts belong to `ingest` or `reconcile`.
    pub fn ingest_observed(&mut self, input: &ClosedBar, detected_at: i64) -> Result<usize, Error> {
        self.ingest_candles(std::slice::from_ref(input), Some(detected_at))
    }

    fn append_daily(&self, entries: &[JournalEntry]) -> Result<(), Error> {
        self.journal
            .append_events(&self.key.stream, entries)
            .map_err(|error| match error {
                JournalError::QueueFull => Error::Backpressure,
                other => storage(other),
            })
    }

    fn ingest_candles(
        &mut self,
        input: &[ClosedBar],
        detected_at: Option<i64>,
    ) -> Result<usize, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        if input.len() > BATCH {
            return Err(Error::Capacity("input batch"));
        }
        let mut pending = BTreeMap::<&str, &ClosedBar>::new();
        let mut records = Vec::with_capacity(input.len());
        let mut count = self.state.bars.len();
        let mut watermark = self.state.available_at;
        for event in input {
            let bar = &event.bar;
            validate_daily_bars(std::slice::from_ref(bar)).map_err(computation)?;
            let existing = pending
                .get(bar.date.as_str())
                .map(|e| (e.revision, &e.bar))
                .or_else(|| {
                    self.state
                        .lookup(&bar.date)
                        .ok()
                        .map(|i| (self.state.metadata[i].revision, &self.state.bars[i].bar))
                });
            if let Some((revision, old)) = existing {
                if revision == event.revision && old == bar {
                    continue;
                }
                if detected_at.is_some() || event.revision <= revision {
                    return Err(Error::Conflict(bar.date.clone()));
                }
            } else {
                if detected_at.is_some()
                    && self
                        .state
                        .bars
                        .last()
                        .is_some_and(|last| last.bar.date >= bar.date)
                {
                    return Err(Error::Invalid(
                        "observed close must advance the daily series",
                    ));
                }
                count += 1;
                if count > MAX_INPUT_BARS {
                    return Err(Error::Capacity("history"));
                }
            }
            if event.available_at < watermark {
                return Err(Error::Invalid("availability order"));
            }
            watermark = event.available_at;
            pending.insert(&bar.date, event);
            let payload = Event::CandleClosed {
                date: bar.date.clone(),
                open: bar.open,
                high: bar.high,
                low: bar.low,
                close: bar.close,
                volume: bar.volume,
                detected_at,
            }
            .encode()?;
            let sequence = self
                .state
                .seq
                .checked_add(records.len() as u64 + 1)
                .ok_or(Error::Capacity("sequence"))?;
            records.push(persistence::candle(
                event,
                sequence,
                payload,
                self.profile.quality,
                existing.is_some(),
            )?);
        }
        if records.is_empty() {
            return Ok(0);
        }
        self.append_daily(&records)?;
        self.recovery_required = true;
        let mut crossings = Vec::new();
        let mode = if detected_at.is_some() {
            Mode::Live
        } else {
            Mode::Replay
        };
        for record in &records {
            crossings.extend(self.state.apply(record, self.profile.budget, mode)?);
        }
        self.publish(&crossings)?;
        Ok(records.len())
    }

    fn publish(&mut self, crossings: &[alerts::Crossing]) -> Result<(), Error> {
        let snapshot = self.state.snapshot(&self.profile)?;
        if self.applied < self.state.seq {
            let outbox = crossings
                .iter()
                .map(|crossing| {
                    crossing.message(&self.alert_prefix, &self.profile.binding.instrument)
                })
                .collect::<Result<Vec<_>, _>>()?;
            persistence::commit(
                &self.journal,
                &self.key,
                self.applied,
                &self.profile,
                &self.state,
                &outbox,
            )?;
            self.applied = self.state.seq;
        }
        if let Some(s) = snapshot {
            self.channel.publish(s);
        }
        self.committed_rows = self.state.bars.len();
        self.committed_revision = self.state.revision;
        self.recovery_required = false;
        Ok(())
    }

    pub fn configure(&mut self, expected: u64, periods: Vec<i32>, at: i64) -> Result<u64, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        if expected != self.state.revision || at < self.state.available_at {
            return Err(Error::Invalid("stale activation"));
        }
        if periods == self.state.periods {
            return Ok(expected);
        }
        let revision = expected
            .checked_add(1)
            .ok_or(Error::Capacity("config revision"))?;
        // The channel owns one current snapshot regardless of its reader count.
        // Older snapshots held only by external readers are outside this owner budget.
        let retained_snapshot_bytes = match self.channel.snapshot().as_deref() {
            Some(snapshot) => {
                snapshot_bytes(snapshot).ok_or(Error::Capacity("activation memory"))?
            }
            None => 0,
        };
        let candidate_budget = Admission {
            limit_bytes: self.profile.budget,
            active_bytes: self.state.plan.allocated_bytes(),
            // Preparation replays directly from this history; there is no second replay Vec.
            replay_buffer_bytes: self
                .state
                .replay_bytes()
                .ok_or(Error::Capacity("activation memory"))?,
            retained_snapshot_bytes,
        }
        .remaining()
        .map_err(computation)?
        .min(plan_budget(self.profile.budget));
        let plan = self.state.prepare(&periods, revision, candidate_budget)?;
        let sequence = self
            .state
            .seq
            .checked_add(1)
            .ok_or(Error::Capacity("sequence"))?;
        let payload = Event::ConfigActivated {
            revision,
            periods: periods.clone(),
        }
        .encode()?;
        let entry = persistence::activation(
            Record {
                sequence,
                timestamp: at,
                revision: 0,
                payload,
            },
            revision,
        );
        self.append_daily(&[entry])?;
        self.recovery_required = true;
        self.state.activate(plan, periods, revision);
        self.state.seq = sequence;
        self.state.available_at = at;
        self.publish(&[])?;
        Ok(revision)
    }

    pub fn rollback(&mut self, expected: u64, at: i64) -> Result<u64, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        let previous = self
            .state
            .previous
            .clone()
            .ok_or(Error::Invalid("no previous generation"))?;
        self.configure(expected, previous, at)
    }
}

impl<J> AnalysisQueries for Runtime<J> {
    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.channel.snapshot()
    }
}

impl<J> AnalysisSubscriptions for Runtime<J> {
    type Subscription = Subscription;
    type Error = Error;

    fn subscribe(&self) -> Result<Subscription, Error> {
        self.channel.subscribe()
    }
}
