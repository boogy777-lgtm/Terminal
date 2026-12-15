//! Pull-only review subscriptions. Coalescing here affects display snapshots,
//! not the observations calculated by the application.
use crate::{BarV2, ReviewedSeriesV1};
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread;
use terminal_domain::multiscale::{check_input_count, validate_periods, Source, TimedBar};

const WORKERS: u32 = 2;
const MAX_QUEUED: usize = 8;
const MAX_SUBSCRIPTIONS: usize = 16;
const MAX_BATCH_SERIES: u32 = 3;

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
        })?;
        slot.current = Some((job, Outcome::Pending));
        Ok(job)
    }

    /// Consumes up to `max_series` complete series (clamped to 1..=3).
    /// A mismatched job/generation never consumes any part of the current snapshot.
    pub fn next_batch(&self, job: ReviewJobV1, max_series: u32) -> ReviewBatchV1 {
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
        let update = if *current == job {
            match outcome {
                Outcome::Pending => Update::Pending,
                Outcome::Running => Update::Running,
                Outcome::Ready(ready) => {
                    let count = ready
                        .len()
                        .min(max_series.clamp(1, MAX_BATCH_SERIES) as usize);
                    let series = ready.drain(..count).collect();
                    let has_more = !ready.is_empty();
                    if !has_more {
                        *outcome = Outcome::Consumed;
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

    /// Cancels pending or undelivered work for this exact job and generation.
    pub fn cancel(&self, job: ReviewJobV1) {
        let mut state = self.state.lock().unwrap();
        if let Some((current, outcome)) = state.as_mut().and_then(|slot| slot.current.as_mut()) {
            if *current == job
                && matches!(
                    outcome,
                    Outcome::Pending | Outcome::Running | Outcome::Ready(_)
                )
            {
                *outcome = Outcome::Cancelled;
                self.pool.queue.remove(self);
            }
        }
    }

    pub fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        if state.take().is_some() {
            self.pool.queue.remove(self);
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
    Ready(VecDeque<ReviewedSeriesV1>),
    Failed(String),
    Cancelled,
    Consumed,
}

struct ReviewInput {
    source: String,
    bars: Vec<BarV2>,
    periods: Vec<i32>,
}

impl ReviewInput {
    fn checked(
        source: String,
        bars: Vec<BarV2>,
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
        Ok(Self {
            source,
            bars,
            periods,
        })
    }
}

struct Work {
    owner: Weak<ReviewSubscriptionV1>,
    job: ReviewJobV1,
    input: ReviewInput,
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

    fn finish(&self, result: Outcome) {
        self.transition(|outcome| {
            if matches!(outcome, Outcome::Running) {
                *outcome = result;
                true
            } else {
                false
            }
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
        // Replay is one bounded synchronous application operation. A cancellation
        // during it suppresses DTO conversion and publication, not that replay quantum.
        let result = terminal_application::analyze_reviewed_v1(
            &self.input.source,
            &bars,
            &self.input.periods,
        );
        if running(&self) {
            let outcome = match result {
                Ok(series) => {
                    Outcome::Ready(series.into_iter().map(ReviewedSeriesV1::from).collect())
                }
                Err(error) => Outcome::Failed(error.to_string()),
            };
            self.finish(outcome);
        }
    }
}

struct Pool {
    queue: Arc<Queue>,
    subscriptions: AtomicUsize,
    next_id: AtomicU64,
}

impl Pool {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Arc::new(Queue::default()),
            subscriptions: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
        })
    }

    fn start() -> Option<Arc<Self>> {
        let pool = Self::new();
        let mut started = false;
        for index in 0..WORKERS {
            let queue = pool.queue.clone();
            started |= thread::Builder::new()
                .name(format!("terminal-review-{index}"))
                .spawn(move || queue.run())
                .is_ok();
        }
        started.then_some(pool)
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
struct Queue {
    jobs: Mutex<VecDeque<Work>>,
    available: Condvar,
}

impl Queue {
    fn enqueue(&self, work: Work) -> Result<(), ReviewSubscriptionErrorV1> {
        let mut jobs = self.jobs.lock().unwrap();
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

    fn run(&self) -> ! {
        loop {
            let work = {
                let jobs = self.jobs.lock().unwrap();
                let mut jobs = self
                    .available
                    .wait_while(jobs, |jobs| jobs.is_empty())
                    .unwrap();
                jobs.pop_front().unwrap()
            };
            // Never take a subscriber lock while holding the queue lock.
            work.run();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit(
        subscription: &Arc<ReviewSubscriptionV1>,
        generation: u64,
    ) -> Result<ReviewJobV1, ReviewSubscriptionErrorV1> {
        subscription
            .clone()
            .submit(generation, "h1".into(), Vec::new(), vec![21, 50])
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
    fn late_work_cannot_publish_after_replacement_cancel_stop_or_drop() {
        let pool = Pool::new();
        let handle = pool.subscribe().unwrap();
        let pop = || pool.queue.jobs.lock().unwrap().pop_front().unwrap();
        let failure = || Outcome::Failed("late result".into());

        let old_job = submit(&handle, 4).unwrap();
        let old = pop();
        assert!(old.start());
        let new_job = submit(&handle, 5).unwrap();
        old.finish(failure());
        assert_eq!(
            handle.next_batch(old_job, 1).update,
            ReviewUpdateV1::Superseded
        );
        let new_work = pop();
        assert!(new_work.start());
        handle.cancel(new_job);
        new_work.finish(failure());
        assert_eq!(
            handle.next_batch(new_job, 1).update,
            ReviewUpdateV1::Cancelled
        );

        let last_job = submit(&handle, 6).unwrap();
        let last = pop();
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
        let in_flight = pop();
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
