//! Pull-only review subscriptions. Coalescing here affects display snapshots,
//! not the observations calculated by the application.
use crate::admission::{LoadTicketV1, WorkerLease};
use crate::{BarV2, ReviewedSeriesV1};
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};
use terminal_domain::multiscale::{check_input_count, validate_periods, Source, TimedBar};

const WORKERS: u32 = 2;
const MAX_QUEUED: usize = 8;
const MAX_SUBSCRIPTIONS: usize = 16;
const MAX_BATCH_SERIES: u32 = 3;
// The Android bridge polls at 25ms; limit first batches to 10/s per executor.
const PUBLICATION_INTERVAL: Duration = Duration::from_millis(100);
// A reader that stops polling must not hold up the other readers.
const PUBLICATION_WAITER_IDLE: Duration = Duration::from_millis(250);
// The expiry thread sleeps until the earliest actual deadline, not on a timer.
const SNAPSHOT_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct ReviewJobV1 {
    pub id: u64,
    pub generation: u64,
}

#[derive(Debug, PartialEq, uniffi::Enum)]
pub enum ReviewUpdateV1 {
    Pending,
    Running,
    Batch {
        series: Vec<ReviewedSeriesV1>,
        has_more: bool,
    },
    Failed {
        reason: String,
    },
    Cancelled,
    Consumed,
    Superseded,
    Stopped,
}

#[derive(Debug, PartialEq, uniffi::Record)]
pub struct ReviewBatchV1 {
    pub job: Option<ReviewJobV1>,
    pub update: ReviewUpdateV1,
}

#[derive(uniffi::Record)]
pub struct ReviewLimitsV1 {
    pub max_workers: u32,
    pub max_queued_jobs: u32,
    pub max_subscriptions: u32,
    pub max_series_per_batch: u32,
}

#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum ReviewSubscriptionErrorV1 {
    WorkerUnavailable,
    TooManySubscriptions,
    QueueFull,
    Stopped,
    JobIdsExhausted,
    InvalidRequest { reason: String },
}

impl fmt::Display for ReviewSubscriptionErrorV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for ReviewSubscriptionErrorV1 {}

/// All facade instances share one process-lifetime executor; workers sleep when idle.
#[derive(uniffi::Object)]
pub struct ReviewFacadeV1 {
    pool: Arc<Pool>,
}

#[uniffi::export]
impl ReviewFacadeV1 {
    #[uniffi::constructor]
    pub fn new() -> Result<Arc<Self>, ReviewSubscriptionErrorV1> {
        static POOL: OnceLock<Option<Arc<Pool>>> = OnceLock::new();
        let pool = POOL
            .get_or_init(Pool::start)
            .as_ref()
            .ok_or(ReviewSubscriptionErrorV1::WorkerUnavailable)?;
        Ok(Arc::new(Self { pool: pool.clone() }))
    }

    pub fn limits(&self) -> ReviewLimitsV1 {
        ReviewLimitsV1 {
            max_workers: WORKERS,
            max_queued_jobs: MAX_QUEUED as u32,
            max_subscriptions: MAX_SUBSCRIPTIONS as u32,
            max_series_per_batch: MAX_BATCH_SERIES,
        }
    }

    pub fn subscribe(&self) -> Result<Arc<ReviewSubscriptionV1>, ReviewSubscriptionErrorV1> {
        self.pool.subscribe()
    }
}

/// One latest display snapshot. `stop` releases its slot immediately; dropping
/// the last UniFFI reference does the same even if stale work is still running.
#[derive(uniffi::Object)]
pub struct ReviewSubscriptionV1 {
    pool: Arc<Pool>,
    state: Mutex<Option<Slot>>,
}

#[uniffi::export]
impl ReviewSubscriptionV1 {
    /// Replaces the previous job on success. A rejected submit leaves it available.
    pub fn submit(
        self: Arc<Self>,
        generation: u64,
        source: String,
        bars: Vec<BarV2>,
        periods: Vec<i32>,
    ) -> Result<ReviewJobV1, ReviewSubscriptionErrorV1> {
        self.submit_inner(generation, source, bars, periods, None)
    }

    /// Submit only after admission. The reservation belongs to this work until
    /// the queue removes it or the worker physically finishes, even if cancelled.
    pub fn submit_admitted(
        self: Arc<Self>,
        generation: u64,
        source: String,
        bars: Vec<BarV2>,
        periods: Vec<i32>,
        ticket: Arc<LoadTicketV1>,
    ) -> Result<ReviewJobV1, ReviewSubscriptionErrorV1> {
        let lease = ticket
            .claim()
            .ok_or_else(|| ReviewSubscriptionErrorV1::InvalidRequest {
                reason: "ticket not admitted, retired, or already assigned".into(),
            })?;
        self.submit_inner(generation, source, bars, periods, Some(lease))
    }

    /// Consumes up to `max_series` complete series (clamped to 1..=3).
    /// A mismatched job/generation never consumes any part of the current snapshot.
    /// First batches share a 100ms executor-wide cadence; additional batches
    /// of that job drain immediately. Unread snapshots expire after 60 seconds.
    pub fn next_batch(&self, job: ReviewJobV1, max_series: u32) -> ReviewBatchV1 {
        self.next_batch_inner(job, max_series)
    }
}

impl ReviewSubscriptionV1 {
    fn submit_inner(
        self: Arc<Self>,
        generation: u64,
        source: String,
        bars: Vec<BarV2>,
        periods: Vec<i32>,
        lease: Option<WorkerLease>,
    ) -> Result<ReviewJobV1, ReviewSubscriptionErrorV1> {
        let mut state = self.state.lock().unwrap();
        let slot = state.as_mut().ok_or(ReviewSubscriptionErrorV1::Stopped)?;
        let input = ReviewInput::checked(source, bars, periods)?;
        let job = ReviewJobV1 {
            id: self.pool.next_id()?,
            generation,
        };
        self.pool.queue.enqueue(Work {
            owner: Arc::downgrade(&self),
            job,
            input,
            lease,
        })?;
        self.pool.reaper.remove(&self);
        if let Some((old, _)) = &slot.current {
            self.pool.publication.remove(old.id);
        }
        slot.current = Some((job, Outcome::Pending));
        Ok(job)
    }

    fn next_batch_inner(&self, job: ReviewJobV1, max_series: u32) -> ReviewBatchV1 {
        self.next_batch_at(job, max_series, Instant::now())
    }

    fn next_batch_at(&self, job: ReviewJobV1, max_series: u32, now: Instant) -> ReviewBatchV1 {
        use ReviewUpdateV1 as Update;
        let mut state = self.state.lock().unwrap();
        let Some(slot) = state.as_mut() else {
            return ReviewBatchV1 {
                job: None,
                update: Update::Stopped,
            };
        };
        let Some((current, outcome)) = slot.current.as_mut() else {
            return ReviewBatchV1 {
                job: None,
                update: Update::Superseded,
            };
        };
        if outcome.expire(self.pool.snapshot_ttl, now) {
            self.pool.reaper.remove(self);
            self.pool.publication.remove(current.id);
        }
        let update = if *current == job {
            match outcome {
                Outcome::Pending => Update::Pending,
                Outcome::Running => Update::Running,
                Outcome::Ready { started: false, .. }
                    if !self.pool.publication.acquire(current.id, now) =>
                {
                    Update::Pending
                }
                Outcome::Ready {
                    series: ready,
                    started,
                    ..
                } => {
                    if !*started {
                        *started = true;
                    }
                    let count = ready
                        .len()
                        .min(max_series.clamp(1, MAX_BATCH_SERIES) as usize);
                    let series = ready.drain(..count).collect();
                    let has_more = !ready.is_empty();
                    if !has_more {
                        *outcome = Outcome::Consumed;
                        self.pool.reaper.remove(self);
                    }
                    Update::Batch { series, has_more }
                }
                Outcome::Failed(reason) => Update::Failed {
                    reason: reason.clone(),
                },
                Outcome::Cancelled => Update::Cancelled,
                Outcome::Consumed => Update::Consumed,
            }
        } else {
            Update::Superseded
        };
        ReviewBatchV1 {
            job: Some(*current),
            update,
        }
    }
}

#[uniffi::export]
impl ReviewSubscriptionV1 {
    /// Cancels pending or undelivered work for this exact job and generation.
    pub fn cancel(&self, job: ReviewJobV1) {
        let mut state = self.state.lock().unwrap();
        if let Some((current, outcome)) = state.as_mut().and_then(|slot| slot.current.as_mut()) {
            if *current == job
                && matches!(
                    outcome,
                    Outcome::Pending | Outcome::Running | Outcome::Ready { .. }
                )
            {
                *outcome = Outcome::Cancelled;
                self.pool.queue.remove(self);
                self.pool.reaper.remove(self);
                self.pool.publication.remove(current.id);
            }
        }
    }

    pub fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        if let Some(slot) = state.take() {
            self.pool.queue.remove(self);
            self.pool.reaper.remove(self);
            if let Some((job, _)) = slot.current {
                self.pool.publication.remove(job.id);
            }
            self.pool.subscriptions.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for ReviewSubscriptionV1 {
    fn drop(&mut self) {
        self.stop();
    }
}

impl ReviewSubscriptionV1 {
    fn transition(&self, job: ReviewJobV1, f: impl FnOnce(&mut Outcome) -> bool) -> bool {
        let mut state = self.state.lock().unwrap();
        match state.as_mut().and_then(|slot| slot.current.as_mut()) {
            Some((current, outcome)) if *current == job => f(outcome),
            _ => false,
        }
    }
}

#[derive(Default)]
struct Slot {
    current: Option<(ReviewJobV1, Outcome)>,
}

enum Outcome {
    Pending,
    Running,
    Ready {
        series: VecDeque<ReviewedSeriesV1>,
        published: Instant,
        started: bool,
    },
    Failed(String),
    Cancelled,
    Consumed,
}

impl Outcome {
    fn expire(&mut self, ttl: Duration, now: Instant) -> bool {
        if matches!(self, Self::Ready { published, .. } if now.saturating_duration_since(*published) >= ttl)
        {
            *self = Self::Consumed;
            true
        } else {
            false
        }
    }
}

struct ReviewInput {
    source: String,
    bars: Vec<BarV2>,
    periods: Vec<i32>,
}

impl ReviewInput {
    fn checked(
        source: String,
        mut bars: Vec<BarV2>,
        periods: Vec<i32>,
    ) -> Result<Self, ReviewSubscriptionErrorV1> {
        let invalid = |reason| ReviewSubscriptionErrorV1::InvalidRequest { reason };
        check_input_count(bars.len()).map_err(|error| invalid(error.to_string()))?;
        Source::parse(&source).map_err(|error| invalid(error.to_string()))?;
        validate_periods(&periods).map_err(|error| invalid(error.to_string()))?;
        // Bound stored bytes as well as row counts. Detailed OHLCV validation runs on the worker.
        if bars.iter().any(|bar| bar.date.len() > 10) {
            return Err(invalid("Expected YYYY-MM-DD dates".into()));
        }
        for bar in &mut bars {
            bar.date = std::mem::take(&mut bar.date).into_boxed_str().into_string();
        }
        Ok(Self {
            source: source.into_boxed_str().into_string(),
            bars: bars.into_boxed_slice().into_vec(),
            periods: periods.into_boxed_slice().into_vec(),
        })
    }
}

struct Work {
    owner: Weak<ReviewSubscriptionV1>,
    job: ReviewJobV1,
    input: ReviewInput,
    lease: Option<WorkerLease>,
}

impl Work {
    fn start(&self) -> bool {
        self.transition(|outcome| {
            if matches!(outcome, Outcome::Pending) {
                *outcome = Outcome::Running;
                true
            } else {
                false
            }
        })
    }

    fn finish(&mut self, result: Outcome) {
        let lease = self.lease.take();
        let Some(handle) = self.owner.upgrade() else {
            return;
        };
        handle.transition(self.job, |outcome| {
            let published = if matches!(outcome, Outcome::Running) {
                if lease.as_ref().is_none_or(WorkerLease::is_live) {
                    if let Outcome::Ready { published, .. } = &result {
                        handle.pool.reaper.schedule(
                            self.owner.clone(),
                            self.job,
                            *published + handle.pool.snapshot_ttl,
                        );
                    }
                    *outcome = result;
                    true
                } else {
                    *outcome = Outcome::Cancelled;
                    false
                }
            } else {
                false
            };
            // Keep the reservation until completion is recorded, before releasing
            // the subscription lock so polling cannot race ticket.finish(true).
            drop(lease);
            published
        });
    }

    fn transition(&self, f: impl FnOnce(&mut Outcome) -> bool) -> bool {
        self.owner
            .upgrade()
            .is_some_and(|handle| handle.transition(self.job, f))
    }

    fn run(mut self) {
        if !self.start() {
            return;
        }
        #[cfg(test)]
        if let Some(gate) = self
            .owner
            .upgrade()
            .and_then(|owner| owner.pool.test_gate.lock().unwrap().clone())
        {
            gate.started.send(self.job).unwrap();
            gate.resume.lock().unwrap().recv().unwrap();
        }
        let running = |work: &Work| work.transition(|outcome| matches!(outcome, Outcome::Running));
        let mut bars: Vec<TimedBar> = Vec::with_capacity(self.input.bars.len());
        for (index, bar) in std::mem::take(&mut self.input.bars).into_iter().enumerate() {
            if index % 64 == 0 && !running(&self) {
                return;
            }
            bars.push(bar.into());
        }
        if !running(&self) {
            return;
        }
        #[cfg(test)]
        let replay_probe = self
            .owner
            .upgrade()
            .and_then(|owner| owner.pool.replay_probe.lock().unwrap().clone());
        #[cfg(test)]
        if let Some(probe) = &replay_probe {
            let _ = probe.gate.started.send(self.job);
            let _ = probe.gate.resume.lock().unwrap().recv();
        }
        // Replay is one bounded synchronous application operation. A cancellation
        // during it suppresses DTO conversion and publication, not that replay quantum.
        let result =
            terminal_runtime::analyze_reviewed_v1(&self.input.source, &bars, &self.input.periods);
        #[cfg(test)]
        if let Some(probe) = &replay_probe {
            let summary = result
                .as_ref()
                .map(|series| {
                    let input_bytes = bars.capacity() * std::mem::size_of::<TimedBar>()
                        + bars
                            .iter()
                            .map(|bar| bar.bar.date.capacity())
                            .sum::<usize>();
                    let output_bytes = series.capacity()
                        * std::mem::size_of::<terminal_application::ReviewedSeries>()
                        + series
                            .iter()
                            .map(|item| {
                                item.series.points.capacity()
                                * std::mem::size_of::<terminal_application::MultiscalePoint>()
                                + item.series.points.iter().map(|point| {
                                    point.bar.bar.date.capacity()
                                        + point.ema.capacity() * std::mem::size_of::<Option<f64>>()
                                }).sum::<usize>()
                                + item.brief.as_ref().map_or(0, |brief| {
                                    brief.events.capacity()
                                        * std::mem::size_of::<terminal_application::Observation>()
                                })
                            })
                            .sum::<usize>();
                    ReplayObservation {
                        series: series.len(),
                        points: series.iter().map(|s| s.series.points.len()).sum(),
                        input_bytes,
                        output_bytes,
                    }
                })
                .map_err(ToString::to_string);
            let _ = probe.completed.send((self.job, summary));
        }
        if running(&self) {
            let outcome = match result {
                Ok(series) => Outcome::Ready {
                    series: series.into_iter().map(ReviewedSeriesV1::from).collect(),
                    published: Instant::now(),
                    started: false,
                },
                Err(error) => Outcome::Failed(error.to_string()),
            };
            drop(bars);
            self.finish(outcome);
        }
    }
}

struct Pool {
    queue: Arc<Queue>,
    subscriptions: AtomicUsize,
    next_id: AtomicU64,
    reaper: Arc<Reaper>,
    publication: Publication,
    snapshot_ttl: Duration,
    #[cfg(test)]
    test_gate: Mutex<Option<Arc<TestGate>>>,
    #[cfg(test)]
    replay_probe: Mutex<Option<Arc<ReplayProbe>>>,
}

impl Pool {
    fn new() -> Arc<Self> {
        Self::with_ttl(SNAPSHOT_TTL)
    }

    fn with_ttl(snapshot_ttl: Duration) -> Arc<Self> {
        Arc::new(Self {
            queue: Arc::new(Queue::default()),
            subscriptions: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            reaper: Arc::new(Reaper::default()),
            publication: Publication::default(),
            snapshot_ttl,
            #[cfg(test)]
            test_gate: Mutex::new(None),
            #[cfg(test)]
            replay_probe: Mutex::new(None),
        })
    }

    fn start() -> Option<Arc<Self>> {
        let pool = Self::new();
        pool.start_threads().then_some(pool)
    }

    fn start_threads(self: &Arc<Self>) -> bool {
        let reaper = self.reaper.clone();
        if thread::Builder::new()
            .name("terminal-review-reaper".into())
            .spawn(move || reaper.run())
            .is_err()
        {
            return false;
        }
        let mut started = false;
        for index in 0..WORKERS {
            let queue = self.queue.clone();
            started |= thread::Builder::new()
                .name(format!("terminal-review-{index}"))
                .spawn(move || queue.run())
                .is_ok();
        }
        started
    }

    fn subscribe(self: &Arc<Self>) -> Result<Arc<ReviewSubscriptionV1>, ReviewSubscriptionErrorV1> {
        self.subscriptions
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_SUBSCRIPTIONS).then_some(count + 1)
            })
            .map_err(|_| ReviewSubscriptionErrorV1::TooManySubscriptions)?;
        Ok(Arc::new(ReviewSubscriptionV1 {
            pool: self.clone(),
            state: Mutex::new(Some(Slot::default())),
        }))
    }

    fn next_id(&self) -> Result<u64, ReviewSubscriptionErrorV1> {
        self.next_id
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| ReviewSubscriptionErrorV1::JobIdsExhausted)
    }
}

#[derive(Default)]
struct Publication {
    state: Mutex<PublicationState>,
}

#[derive(Default)]
struct PublicationState {
    next: Option<Instant>,
    waiting: VecDeque<(u64, Instant)>,
}

impl Publication {
    fn acquire(&self, id: u64, now: Instant) -> bool {
        let mut state = self.state.lock().unwrap();
        state
            .waiting
            .retain(|(_, seen)| now.saturating_duration_since(*seen) < PUBLICATION_WAITER_IDLE);
        if let Some((_, seen)) = state.waiting.iter_mut().find(|(waiting, _)| *waiting == id) {
            *seen = now;
        } else {
            state.waiting.push_back((id, now));
        }
        if state
            .waiting
            .front()
            .is_some_and(|(waiting, _)| *waiting == id)
            && state.next.is_none_or(|next| now >= next)
        {
            state.waiting.pop_front();
            state.next = Some(now + PUBLICATION_INTERVAL);
            true
        } else {
            false
        }
    }

    fn remove(&self, id: u64) {
        self.state
            .lock()
            .unwrap()
            .waiting
            .retain(|(waiting, _)| *waiting != id);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.reaper.shutdown();
        self.queue.shutdown();
    }
}

#[derive(Default)]
struct Reaper {
    state: Mutex<ReaperState>,
    changed: Condvar,
}

#[derive(Default)]
struct ReaperState {
    entries: Vec<Expiry>,
    stopped: bool,
}

struct Expiry {
    owner: Weak<ReviewSubscriptionV1>,
    job: ReviewJobV1,
    deadline: Instant,
}

impl Reaper {
    fn schedule(&self, owner: Weak<ReviewSubscriptionV1>, job: ReviewJobV1, deadline: Instant) {
        let mut state = self.state.lock().unwrap();
        state.entries.retain(|entry| !entry.owner.ptr_eq(&owner));
        state.entries.push(Expiry {
            owner,
            job,
            deadline,
        });
        self.changed.notify_one();
    }

    fn remove(&self, owner: &ReviewSubscriptionV1) {
        let mut state = self.state.lock().unwrap();
        let before = state.entries.len();
        state
            .entries
            .retain(|entry| !std::ptr::eq(entry.owner.as_ptr(), owner));
        if state.entries.len() != before {
            self.changed.notify_one();
        }
    }

    fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        state.entries.clear();
        self.changed.notify_one();
    }

    fn run(&self) {
        loop {
            let entry = {
                let mut state = self.state.lock().unwrap();
                loop {
                    if state.stopped {
                        return;
                    }
                    let Some((index, deadline)) = state
                        .entries
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, entry)| entry.deadline)
                        .map(|(index, entry)| (index, entry.deadline))
                    else {
                        state = self.changed.wait(state).unwrap();
                        continue;
                    };
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break state.entries.swap_remove(index);
                    }
                    state = self.changed.wait_timeout(state, remaining).unwrap().0;
                }
            };
            // Never take a subscriber lock under the reaper lock: submission,
            // cancellation and stop take them in the opposite order.
            if let Some(handle) = entry.owner.upgrade() {
                let ttl = handle.pool.snapshot_ttl;
                if handle.transition(entry.job, |outcome| outcome.expire(ttl, Instant::now())) {
                    handle.pool.publication.remove(entry.job.id);
                }
            }
        }
    }
}

#[cfg(test)]
struct TestGate {
    started: std::sync::mpsc::Sender<ReviewJobV1>,
    resume: Mutex<std::sync::mpsc::Receiver<()>>,
}

#[cfg(test)]
struct ReplayProbe {
    gate: TestGate,
    completed: std::sync::mpsc::Sender<(ReviewJobV1, Result<ReplayObservation, String>)>,
    returned: std::sync::mpsc::Sender<ReviewJobV1>,
}

#[cfg(test)]
struct ReplayObservation {
    series: usize,
    points: usize,
    input_bytes: usize,
    output_bytes: usize,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<VecDeque<Work>>,
    available: Condvar,
    stopped: AtomicBool,
}

impl Queue {
    fn enqueue(&self, work: Work) -> Result<(), ReviewSubscriptionErrorV1> {
        let mut jobs = self.jobs.lock().unwrap();
        if self.stopped.load(Ordering::Relaxed) {
            return Err(ReviewSubscriptionErrorV1::Stopped);
        }
        if let Some(index) = jobs
            .iter()
            .position(|pending| pending.owner.ptr_eq(&work.owner))
        {
            jobs[index] = work;
        } else {
            if jobs.len() == MAX_QUEUED {
                return Err(ReviewSubscriptionErrorV1::QueueFull);
            }
            jobs.push_back(work);
        }
        self.available.notify_one();
        Ok(())
    }

    fn remove(&self, owner: &ReviewSubscriptionV1) {
        self.jobs
            .lock()
            .unwrap()
            .retain(|work| !std::ptr::eq(work.owner.as_ptr(), owner));
    }

    fn shutdown(&self) {
        let mut jobs = self.jobs.lock().unwrap();
        self.stopped.store(true, Ordering::Relaxed);
        jobs.clear();
        self.available.notify_all();
    }

    fn run(&self) {
        loop {
            let work = {
                let jobs = self.jobs.lock().unwrap();
                let mut jobs = self
                    .available
                    .wait_while(jobs, |jobs| {
                        jobs.is_empty() && !self.stopped.load(Ordering::Relaxed)
                    })
                    .unwrap();
                let Some(work) = jobs.pop_front() else { return };
                work
            };
            // Never take a subscriber lock while holding the queue lock.
            #[cfg(test)]
            let probe = work.owner.upgrade().and_then(|owner| {
                owner
                    .pool
                    .replay_probe
                    .lock()
                    .unwrap()
                    .clone()
                    .map(|probe| (probe, work.job))
            });
            work.run();
            #[cfg(test)]
            if let Some((probe, job)) = probe {
                let _ = probe.returned.send(job);
            }
        }
    }
}

#[cfg(test)]
#[path = "subscriptions_slow_tests.rs"]
mod slow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::{Admission, LoadClassV1};

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !predicate() {
            assert!(
                Instant::now() < deadline,
                "executor did not progress within 10s"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn submit(
        subscription: &Arc<ReviewSubscriptionV1>,
        generation: u64,
    ) -> Result<ReviewJobV1, ReviewSubscriptionErrorV1> {
        subscription
            .clone()
            .submit(generation, "h1".into(), Vec::new(), vec![21, 50])
    }

    #[test]
    fn admitted_worker_keeps_charge_until_cancelled_work_really_returns() {
        let admission = Admission::new();
        let ticket = admission
            .request(LoadClassV1::Study, "review".into())
            .unwrap();
        let other = admission
            .request(LoadClassV1::Study, "other".into())
            .unwrap();
        assert!(ticket.admitted() && other.admitted());
        let pool = Pool::new();
        let subscription = pool.subscribe().unwrap();
        let job = subscription
            .clone()
            .submit_admitted(1, "h1".into(), Vec::new(), vec![21], ticket.clone())
            .unwrap();
        assert!(subscription
            .clone()
            .submit_admitted(2, "h1".into(), Vec::new(), vec![21], ticket.clone(),)
            .is_err());
        let work = pool.queue.jobs.lock().unwrap().pop_front().unwrap();
        let mut slot = subscription.state.lock().unwrap();
        slot.as_mut().unwrap().current = Some((job, Outcome::Cancelled));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            work.run();
        });
        ready_rx.recv().unwrap();
        assert!(!ticket.finish(false));
        let selected = admission
            .request(LoadClassV1::Selected, "waiting".into())
            .unwrap();
        assert!(!selected.admitted());
        assert_eq!(admission.memory_used(), 96 * 1024 * 1024);
        drop(slot);
        worker.join().unwrap();
        assert!(selected.admitted());
        assert!(!ticket.finish(true));
        assert!(selected.finish(true) && other.finish(true));
        assert_eq!(admission.memory_used(), 0);
    }

    // ENG-10 / round 11: offline locked workspace dependencies, native Rust test.
    // Before-run budgets: 16 publications, 260 bars, 3 series/snapshot,
    // one retained snapshot, <=3 series/batch, <=600 points/series,
    // 120ms TTL; one additional publication checks batch release.
    // Timings are observations, not real-time scheduling guarantees.
    #[test]
    fn stalled_reader_profile_uses_executor_and_releases_snapshots() {
        const PUBLICATIONS: u32 = 16;
        const TTL: Duration = Duration::from_millis(120);
        let pool = Pool::with_ttl(TTL);
        assert!(pool.start_threads());
        let handle = pool.subscribe().unwrap();
        let profile_start = Instant::now();
        let mut previous = None;
        let mut previous_published = None;
        let mut retained_peak = 0;
        let mut series_peak = 0;
        let mut points_peak = 0;
        let mut replacement_ages = Vec::new();

        for generation in 0..PUBLICATIONS {
            let bars = terminal_application::fixture::daily(generation, 260)
                .into_iter()
                .map(BarV2::from)
                .collect();
            let job = handle
                .clone()
                .submit(u64::from(generation), "h1".into(), bars, vec![9, 21, 50])
                .unwrap();
            if let Some(published) = previous_published {
                replacement_ages.push(Instant::now().duration_since(published));
            }
            if let Some(old) = previous {
                assert_eq!(
                    handle.next_batch(old, u32::MAX).update,
                    ReviewUpdateV1::Superseded
                );
            }
            wait_until(|| {
                let state = handle.state.lock().unwrap();
                matches!(state.as_ref().unwrap().current.as_ref(),
                    Some((current, Outcome::Ready { .. })) if *current == job)
            });
            let state = handle.state.lock().unwrap();
            let Some((
                current,
                Outcome::Ready {
                    series, published, ..
                },
            )) = state.as_ref().unwrap().current.as_ref()
            else {
                panic!("worker did not publish the expected snapshot");
            };
            assert_eq!(*current, job);
            retained_peak = retained_peak.max(1);
            series_peak = series_peak.max(series.len());
            assert_eq!(series.len(), 3);
            for item in series {
                points_peak = points_peak.max(item.points.len());
                assert!(item.points.len() <= 600);
            }
            previous_published = Some(*published);
            previous = Some(job);
        }

        let last = previous.unwrap();
        let published = {
            let state = handle.state.lock().unwrap();
            let Some((_, Outcome::Ready { published, .. })) =
                state.as_ref().unwrap().current.as_ref()
            else {
                panic!("last snapshot missing")
            };
            *published
        };
        // Do not call next_batch: the independent reaper must release an idle reader.
        wait_until(|| {
            let state = handle.state.lock().unwrap();
            matches!(
                state.as_ref().unwrap().current.as_ref(),
                Some((_, Outcome::Consumed))
            )
        });
        let expiry_age = published.elapsed();
        assert!(expiry_age >= TTL);
        assert_eq!(
            handle.next_batch(last, u32::MAX).update,
            ReviewUpdateV1::Consumed
        );
        assert_eq!((retained_peak, series_peak), (1, 3));
        assert_eq!(replacement_ages.len(), PUBLICATIONS as usize - 1);
        assert!(pool.queue.jobs.lock().unwrap().len() <= MAX_QUEUED);
        println!(
            "FFI-SLOW budget completions={PUBLICATIONS} bars=260 retained<=1 series<=3 batch<=3 points/series<=600 ttl={TTL:?}; observed completions={PUBLICATIONS} replacement_releases={} peak_retained={retained_peak} peak_series={series_peak} peak_points={points_peak} expiry_releases=1 expiry_age={expiry_age:?} run={:?} replacement_age_max={:?}",
            replacement_ages.len(),
            profile_start.elapsed(), replacement_ages.into_iter().max().unwrap()
        );
        let bars = terminal_application::fixture::daily(100, 260)
            .into_iter()
            .map(BarV2::from)
            .collect();
        let batch_job = handle
            .clone()
            .submit(100, "h1".into(), bars, vec![9, 21, 50])
            .unwrap();
        wait_until(|| {
            let state = handle.state.lock().unwrap();
            matches!(state.as_ref().unwrap().current.as_ref(),
                Some((current, Outcome::Ready { .. })) if *current == batch_job)
        });
        for (requested, expected, more) in [(0, 1, true), (u32::MAX, 2, false)] {
            let ReviewUpdateV1::Batch { series, has_more } =
                handle.next_batch(batch_job, requested).update
            else {
                panic!("expected bounded batch")
            };
            assert_eq!(series.len(), expected);
            assert!(series.len() <= MAX_BATCH_SERIES as usize);
            assert_eq!(has_more, more);
        }
        assert_eq!(
            handle.next_batch(batch_job, 1).update,
            ReviewUpdateV1::Consumed
        );
        handle.stop();
    }

    #[test]
    fn real_worker_cancelled_admission_stays_charged_until_return_and_cannot_publish() {
        let pool = Pool::new();
        assert!(pool.start_threads());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        *pool.test_gate.lock().unwrap() = Some(Arc::new(TestGate {
            started: started_tx,
            resume: Mutex::new(resume_rx),
        }));
        let admission = Admission::new();
        let ticket = admission
            .request(LoadClassV1::Study, "review".into())
            .unwrap();
        let other = admission
            .request(LoadClassV1::Study, "other".into())
            .unwrap();
        assert!(ticket.admitted() && other.admitted());
        let handle = pool.subscribe().unwrap();
        let old = handle
            .clone()
            .submit_admitted(1, "h1".into(), Vec::new(), vec![21], ticket.clone())
            .unwrap();
        assert_eq!(
            started_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            old
        );
        handle.cancel(old);
        assert_eq!(handle.next_batch(old, 1).update, ReviewUpdateV1::Cancelled);
        assert!(!ticket.finish(false));
        let waiting = admission
            .request(LoadClassV1::Selected, "waiting".into())
            .unwrap();
        assert!(!waiting.admitted());
        assert_eq!(admission.memory_used(), 96 * 1024 * 1024);
        *pool.test_gate.lock().unwrap() = None;
        let new = submit(&handle, 2).unwrap();
        wait_until(|| {
            let state = handle.state.lock().unwrap();
            matches!(state.as_ref().unwrap().current.as_ref(),
                Some((current, Outcome::Ready { .. })) if *current == new)
        });
        resume_tx.send(()).unwrap();
        wait_until(|| waiting.admitted());
        assert_eq!(handle.next_batch(old, 1).update, ReviewUpdateV1::Superseded);
        assert!(matches!(
            handle.next_batch(new, 1).update,
            ReviewUpdateV1::Batch { .. }
        ));
        assert!(!ticket.finish(true));
        assert!(waiting.finish(true) && other.finish(true));
        assert_eq!(admission.memory_used(), 0);
    }

    #[test]
    fn cancelled_queued_review_releases_its_owned_reservation() {
        let admission = Admission::new();
        let ticket = admission
            .request(LoadClassV1::Study, "review".into())
            .unwrap();
        assert!(ticket.admitted());
        let pool = Pool::new();
        let subscription = pool.subscribe().unwrap();
        let job = subscription
            .clone()
            .submit_admitted(1, "h1".into(), Vec::new(), vec![21], ticket.clone())
            .unwrap();
        assert!(!ticket.finish(false));
        assert_eq!(admission.memory_used(), 48 * 1024 * 1024);
        subscription.cancel(job);
        assert_eq!(admission.memory_used(), 0);
    }

    #[test]
    fn queue_is_bounded_and_cancel_reclaims_capacity_without_a_worker() {
        let pool = Pool::new();
        let handles: Vec<_> = (0..=MAX_QUEUED)
            .map(|_| pool.subscribe().unwrap())
            .collect();
        let jobs: Vec<_> = handles[..MAX_QUEUED]
            .iter()
            .map(|handle| submit(handle, 0).unwrap())
            .collect();
        let extra = &handles[MAX_QUEUED];
        assert_eq!(submit(extra, 0), Err(ReviewSubscriptionErrorV1::QueueFull));

        let replacement = submit(&handles[0], 1).unwrap();
        assert_eq!(pool.queue.jobs.lock().unwrap().len(), MAX_QUEUED);
        handles[0].cancel(jobs[0]);
        assert_eq!(
            handles[0].next_batch(replacement, 1).update,
            ReviewUpdateV1::Pending
        );
        handles[0].cancel(replacement);
        handles[0].cancel(replacement);
        assert_eq!(
            handles[0].next_batch(replacement, 1).update,
            ReviewUpdateV1::Cancelled
        );
        assert!(submit(extra, 0).is_ok());
        assert_eq!(pool.queue.jobs.lock().unwrap().len(), MAX_QUEUED);
    }

    #[test]
    fn queued_and_executing_inputs_have_bounded_owned_capacity() {
        use terminal_domain::multiscale::{MAX_INPUT_BARS, MAX_PERIODS};

        fn oversized() -> (String, Vec<BarV2>, Vec<i32>) {
            let mut source = String::with_capacity(4096);
            source.push_str("mo1");
            let mut bars = Vec::with_capacity(MAX_INPUT_BARS * 2);
            for _ in 0..MAX_INPUT_BARS {
                let mut date = String::with_capacity(128);
                date.push_str("2024-01-01");
                bars.push(BarV2 {
                    date,
                    minute: 0,
                    open: 1,
                    high: 1,
                    low: 1,
                    close: 1,
                    volume: 0,
                });
            }
            let mut periods = Vec::with_capacity(MAX_PERIODS * 4);
            periods.extend(1..=MAX_PERIODS as i32);
            (source, bars, periods)
        }

        fn bytes(input: &ReviewInput) -> usize {
            assert_eq!(input.source.capacity(), input.source.len());
            assert_eq!(input.bars.capacity(), input.bars.len());
            assert_eq!(input.periods.capacity(), input.periods.len());
            assert!(input.bars.iter().all(|bar| bar.date.capacity() == 10));
            input.source.capacity()
                + input.bars.capacity() * std::mem::size_of::<BarV2>()
                + input.periods.capacity() * std::mem::size_of::<i32>()
                + input
                    .bars
                    .iter()
                    .map(|bar| bar.date.capacity())
                    .sum::<usize>()
        }

        let pool = Pool::new();
        let handles: Vec<_> = (0..MAX_QUEUED + WORKERS as usize)
            .map(|_| pool.subscribe().unwrap())
            .collect();
        let submit_oversized = |index: usize, generation| {
            let (source, bars, periods) = oversized();
            handles[index]
                .clone()
                .submit(generation, source, bars, periods)
                .unwrap()
        };
        let mut executing = Vec::new();
        for index in 0..WORKERS as usize {
            submit_oversized(index, 0);
            let work = pool.queue.jobs.lock().unwrap().pop_front().unwrap();
            assert!(work.start());
            executing.push(work);
        }
        let jobs: Vec<_> = (WORKERS as usize..handles.len())
            .map(|index| submit_oversized(index, 0))
            .collect();
        let max_source = Source::ALL.iter().map(|s| s.id().len()).max().unwrap();
        let per_input = max_source
            + MAX_INPUT_BARS * (std::mem::size_of::<BarV2>() + 10)
            + MAX_PERIODS * std::mem::size_of::<i32>();
        let total = {
            let queue = pool.queue.jobs.lock().unwrap();
            assert_eq!(queue.len(), MAX_QUEUED);
            queue
                .iter()
                .chain(&executing)
                .map(|w| bytes(&w.input))
                .sum::<usize>()
        };
        assert!(total <= (MAX_QUEUED + WORKERS as usize) * per_input);
        println!("review input heap capacity: {total} bytes across {MAX_QUEUED} queued + {WORKERS} executing; bound {} bytes (excludes allocator overhead)", (MAX_QUEUED + WORKERS as usize) * per_input);

        let first = WORKERS as usize;
        let replacement = submit_oversized(first, 1);
        assert_eq!(
            handles[first].next_batch(jobs[0], 1).update,
            ReviewUpdateV1::Superseded
        );
        handles[first].cancel(jobs[0]);
        assert_eq!(pool.queue.jobs.lock().unwrap().len(), MAX_QUEUED);
        handles[first].cancel(replacement);
        assert_eq!(pool.queue.jobs.lock().unwrap().len(), MAX_QUEUED - 1);
        handles[0].cancel(executing[0].job);
        assert!(bytes(&executing[0].input) <= per_input);
        assert_eq!(
            handles[0].next_batch(executing[0].job, 1).update,
            ReviewUpdateV1::Cancelled
        );
    }

    #[test]
    fn checked_input_keeps_already_tight_allocations() {
        let source = String::from("h1");
        let bars = vec![BarV2 {
            date: String::from("2024-01-01"),
            minute: 0,
            open: 1,
            high: 1,
            low: 1,
            close: 1,
            volume: 0,
        }];
        let periods = vec![21];
        let pointers = (
            source.as_ptr(),
            bars.as_ptr(),
            bars[0].date.as_ptr(),
            periods.as_ptr(),
        );
        let input = ReviewInput::checked(source, bars, periods).unwrap();
        assert_eq!(
            pointers,
            (
                input.source.as_ptr(),
                input.bars.as_ptr(),
                input.bars[0].date.as_ptr(),
                input.periods.as_ptr()
            )
        );
    }

    #[test]
    fn late_work_cannot_publish_after_replacement_cancel_stop_or_drop() {
        let pool = Pool::new();
        let handle = pool.subscribe().unwrap();
        let pop = || pool.queue.jobs.lock().unwrap().pop_front().unwrap();
        let failure = || Outcome::Failed("late result".into());

        let old_job = submit(&handle, 4).unwrap();
        let mut old = pop();
        assert!(old.start());
        let new_job = submit(&handle, 5).unwrap();
        old.finish(failure());
        assert_eq!(
            handle.next_batch(old_job, 1).update,
            ReviewUpdateV1::Superseded
        );
        let mut new_work = pop();
        assert!(new_work.start());
        handle.cancel(new_job);
        new_work.finish(failure());
        assert_eq!(
            handle.next_batch(new_job, 1).update,
            ReviewUpdateV1::Cancelled
        );

        let last_job = submit(&handle, 6).unwrap();
        let mut last = pop();
        assert!(last.start());
        handle.stop();
        handle.stop();
        last.finish(failure());
        assert_eq!(
            handle.next_batch(last_job, 1).update,
            ReviewUpdateV1::Stopped
        );
        assert_eq!(submit(&handle, 7), Err(ReviewSubscriptionErrorV1::Stopped));
        assert_eq!(pool.subscriptions.load(Ordering::Relaxed), 0);

        let dropped = pool.subscribe().unwrap();
        submit(&dropped, 8).unwrap();
        let mut in_flight = pop();
        assert!(in_flight.start());
        submit(&dropped, 9).unwrap();
        drop(dropped);
        in_flight.finish(failure());
        assert!(in_flight.owner.upgrade().is_none());
        assert!(pool.queue.jobs.lock().unwrap().is_empty());
        assert_eq!(pool.subscriptions.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn unread_results_do_not_accumulate_and_a_stale_cursor_cannot_consume() {
        let pool = Pool::new();
        let handle = pool.subscribe().unwrap();
        let mut previous = None;
        for generation in 0..40 {
            let bars = terminal_application::fixture::daily(generation, 1)
                .into_iter()
                .map(BarV2::from)
                .collect();
            let job = Arc::clone(&handle)
                .submit(u64::from(generation), "h1".into(), bars, vec![21, 50])
                .unwrap();
            let work = pool.queue.jobs.lock().unwrap().pop_front().unwrap();
            work.run();
            if let Some(stale) = previous {
                assert_eq!(
                    handle.next_batch(stale, u32::MAX),
                    ReviewBatchV1 {
                        job: Some(job),
                        update: ReviewUpdateV1::Superseded
                    },
                );
            }
            previous = Some(job);
        }

        let job = previous.unwrap();
        let wrong_generation = ReviewJobV1 {
            generation: job.generation - 1,
            ..job
        };
        handle.cancel(wrong_generation);
        assert_eq!(
            handle.next_batch(wrong_generation, 1).update,
            ReviewUpdateV1::Superseded
        );
        for (frame, has_more) in [("h1", true), ("h4", true), ("h12", false)] {
            let ReviewUpdateV1::Batch {
                series,
                has_more: more,
            } = handle.next_batch(job, 0).update
            else {
                panic!("latest snapshot not available");
            };
            assert_eq!(series.len(), 1);
            assert_eq!(series[0].timeframe, frame);
            assert_eq!(
                series[0].points[0].bar.close,
                terminal_application::fixture::daily(39, 1)[0].bar.close
            );
            assert_eq!(more, has_more);
        }
        assert_eq!(
            handle.next_batch(job, u32::MAX).update,
            ReviewUpdateV1::Consumed
        );
    }

    #[test]
    fn handle_limit_counts_live_slots_not_stopped_wrappers() {
        let pool = Pool::new();
        let mut handles: Vec<_> = (0..MAX_SUBSCRIPTIONS)
            .map(|_| pool.subscribe().unwrap())
            .collect();
        assert!(matches!(
            pool.subscribe(),
            Err(ReviewSubscriptionErrorV1::TooManySubscriptions)
        ));
        handles[0].stop();
        handles[0].stop();
        handles.push(pool.subscribe().unwrap());
        assert!(matches!(
            pool.subscribe(),
            Err(ReviewSubscriptionErrorV1::TooManySubscriptions)
        ));
        drop(handles.pop());
        assert!(pool.subscribe().is_ok());
    }
}
