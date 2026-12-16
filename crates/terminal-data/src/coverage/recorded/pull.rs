use super::*;
use std::time::Duration;

/// Why an automatic retry is waiting for its caller-supplied deadline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullWait {
    Provider(ProviderError),
    Incomplete,
}

/// A stopped pull needs an explicit resume after its cause is repaired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullPause {
    Provider(ProviderError),
    IdentityMismatch,
    InvalidEvidence(CoverageError),
    /// Immutable recorded pages cannot be repaired by retrying this terminator.
    /// Start a fresh recovery window.
    IncompleteRecorded,
    AttemptLimit,
    DeadlineOverflow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullStatus {
    Ready,
    Waiting {
        until: Duration,
        reason: PullWait,
    },
    Paused(PullPause),
    Backpressure,
    /// An ambiguous journal operation requires reopening the recorded job.
    ReopenRequired,
    Complete,
}

/// One caller-driven, in-memory admission owner for a durable recorded job.
///
/// `now` is monotonic time from one caller-selected origin. Retry deadlines and
/// attempt counts are intentionally scoped to this owner, not persisted in the
/// journal: keep the owner alive while waiting, including across repairs.
/// A new owner after process restart needs an independently restored admission
/// deadline if the caller must enforce a previous server quota across restarts.
pub struct RecordedPull<'a> {
    recorded: RecordedBackfill<'a>,
    max_attempts: NonZeroUsize,
    retry_delay: Duration,
    attempts: usize,
    last_now: Option<Duration>,
    status: PullStatus,
    pending: Option<HistoryPage>,
    journal_error: Option<RecordedError>,
}

impl<'a> RecordedPull<'a> {
    pub fn new(
        recorded: RecordedBackfill<'a>,
        max_attempts: NonZeroUsize,
        retry_delay: Duration,
    ) -> Self {
        Self {
            recorded,
            max_attempts,
            retry_delay,
            attempts: 0,
            last_now: None,
            status: PullStatus::Ready,
            pending: None,
            journal_error: None,
        }
    }

    pub fn status(&self) -> &PullStatus {
        &self.status
    }

    pub fn attempts(&self) -> usize {
        self.attempts
    }

    pub fn journal_error(&self) -> Option<&RecordedError> {
        self.journal_error.as_ref()
    }

    /// Progress is diagnostic; un-applied candles are not a publication.
    pub fn recorded(&self) -> &RecordedBackfill<'a> {
        &self.recorded
    }

    /// Only a complete, durably applied result may be published.
    pub fn published(&self) -> Option<&Backfill> {
        let job = self.recorded.job();
        (job.applied_cursor() > 0
            && job.applied_cursor() == job.ingested_cursor()
            && job.complete())
        .then_some(job)
    }

    /// Explicitly grants a fresh attempt budget after external repair.
    /// Waiting deadlines cannot be shortened, even by an early resume.
    pub fn resume(&mut self, now: Duration) -> Result<(), &'static str> {
        self.observe_time(now)?;
        match self.status {
            PullStatus::Paused(PullPause::DeadlineOverflow | PullPause::IncompleteRecorded)
            | PullStatus::ReopenRequired => Err("reopen or external admission recovery required"),
            PullStatus::Paused(_) => {
                self.attempts = 0;
                self.status = PullStatus::Ready;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Perform at most one provider request, or retry a pending journal write.
    pub fn step(
        &mut self,
        provider: &dyn MarketDataProvider,
        now: Duration,
    ) -> Result<&PullStatus, &'static str> {
        self.observe_time(now)?;
        if matches!(
            self.status,
            PullStatus::Complete | PullStatus::ReopenRequired | PullStatus::Paused(_)
        ) {
            return Ok(&self.status);
        }
        if let PullStatus::Waiting { until, .. } = self.status {
            if now < until {
                return Ok(&self.status);
            }
            self.status = PullStatus::Ready;
        }
        let request = self.recorded.job().request();
        if !matches!(&request.series().source, SeriesSource::Provider(id) if *id == provider.definition().id)
            || request.scope().connection != provider.connection().id
        {
            self.status = PullStatus::Paused(PullPause::IdentityMismatch);
            return Ok(&self.status);
        }
        if self.pending.is_some() {
            self.write_pending();
            return Ok(&self.status);
        }
        if self.recorded.job().ended() {
            if self.recorded.job().complete() {
                self.apply();
            } else {
                self.status = PullStatus::Paused(PullPause::IncompleteRecorded);
            }
            return Ok(&self.status);
        }
        if self.attempts == self.max_attempts.get() {
            self.status = PullStatus::Paused(PullPause::AttemptLimit);
            return Ok(&self.status);
        }
        self.attempts += 1;
        match provider.get_history(request, self.recorded.job().next_cursor()) {
            Ok(page) => self.accept(page, now),
            Err(error) => match error {
                ProviderError::Unavailable => {
                    self.wait(now, self.retry_delay, PullWait::Provider(error));
                }
                ProviderError::Quota {
                    retry_after_seconds,
                } => {
                    let delay = retry_after_seconds
                        .map(Duration::from_secs)
                        .unwrap_or_default()
                        .max(self.retry_delay);
                    self.wait(now, delay, PullWait::Provider(error));
                }
                ProviderError::Unsupported(_)
                | ProviderError::AuthRequired
                | ProviderError::NotEntitled
                | ProviderError::NotFound
                | ProviderError::Ambiguous(_)
                | ProviderError::InvalidRequest(_)
                | ProviderError::InvalidResponse(_) => {
                    self.status = PullStatus::Paused(PullPause::Provider(error));
                }
            },
        }
        Ok(&self.status)
    }

    fn observe_time(&mut self, now: Duration) -> Result<(), &'static str> {
        if self.last_now.is_some_and(|last| now < last) {
            return Err("monotonic clock regressed");
        }
        self.last_now = Some(now);
        Ok(())
    }

    fn wait(&mut self, now: Duration, delay: Duration, reason: PullWait) {
        self.status = match now.checked_add(delay) {
            Some(until) => PullStatus::Waiting { until, reason },
            None => PullStatus::Paused(PullPause::DeadlineOverflow),
        };
    }

    fn accept(&mut self, page: HistoryPage, now: Duration) {
        let job = self.recorded.job();
        let inserted = match job.validate_page(&page) {
            Ok(count) => count,
            Err(error) => {
                self.status = PullStatus::Paused(PullPause::InvalidEvidence(error));
                return;
            }
        };
        if !matches!(page.end, PageEnd::Next(_)) {
            let missing = job.bars.len() + inserted != job.request.slots.len();
            if job.bars.values().any(|bar| bar.finality != Finality::Final)
                || (missing && page.candles.is_empty() && job.ingested > 0)
            {
                self.status = PullStatus::Paused(PullPause::IncompleteRecorded);
                return;
            }
            if missing
                || matches!(page.end, PageEnd::Unknown)
                || page
                    .candles
                    .iter()
                    .any(|bar| bar.finality != Finality::Final)
            {
                self.wait(now, self.retry_delay, PullWait::Incomplete);
                return;
            }
        }
        self.pending = Some(page);
        self.write_pending();
    }

    fn write_pending(&mut self) {
        match self.recorded.write_validated(&mut self.pending) {
            Ok(()) => {
                self.journal_error = None;
                if self.recorded.job().ended() {
                    self.apply();
                } else {
                    self.status = PullStatus::Ready;
                }
            }
            Err(error) => {
                if matches!(error, RecordedError::Journal(JournalError::QueueFull)) {
                    self.status = PullStatus::Backpressure;
                } else {
                    self.pending = None;
                    self.status = PullStatus::ReopenRequired;
                }
                self.journal_error = Some(error);
            }
        }
    }

    fn apply(&mut self) {
        match self.recorded.apply() {
            Ok(_) => {
                self.journal_error = None;
                self.status = PullStatus::Complete;
            }
            Err(error) => {
                self.status = if matches!(error, RecordedError::Journal(JournalError::QueueFull)) {
                    PullStatus::Backpressure
                } else {
                    PullStatus::ReopenRequired
                };
                self.journal_error = Some(error);
            }
        }
    }
}
