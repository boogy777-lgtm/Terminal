//! Portable owner for cooperative walk-forward jobs. The runtime can defer
//! research during recovery by withholding calls to [`ResearchJobs::advance`].

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use terminal_analytics::macro_context::SeriesKey;

use crate::evaluation::{Fold, Plan, Report, WalkForward};
use crate::hypotheses::{Definition, MacroRule, PositioningRule, PositioningStudyRule};
use crate::{Dataset, Error, Scope};

/// Unique within one owner; IDs are never reassigned by that owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct JobId(u64);

impl JobId {
    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Includes queued jobs and any started, incomplete job.
    pub max_pending_jobs: usize,
    /// Includes completed and cancelled entries until explicitly forgotten.
    pub max_resident_jobs: usize,
    pub max_examples_per_job: usize,
    pub max_folds_per_job: usize,
    /// Combined UTF-8 string allocation capacity of the input identifiers.
    pub max_identifier_bytes_per_job: usize,
    /// Total outstanding fold work across pending jobs. Each fold is charged
    /// one unit for setup/scoring plus one per dataset example scanned.
    pub max_pending_work: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quota {
    PendingJobs,
    ResidentJobs,
    Examples,
    Folds,
    IdentifierBytes,
    Work,
}

#[derive(Debug)]
pub enum SubmitError {
    Quota(Quota),
    Invalid(Error),
    IdExhausted,
}

impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Quota(quota) => write!(f, "research job quota exceeded: {quota:?}"),
            Self::Invalid(error) => error.fmt(f),
            Self::IdExhausted => f.write_str("research job IDs exhausted"),
        }
    }
}

impl std::error::Error for SubmitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Running,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobStatus {
    pub phase: Phase,
    pub completed_folds: usize,
    pub total_folds: usize,
}

struct Pending {
    id: JobId,
    data: Dataset,
    folds: Box<[Fold]>,
    evaluation: WalkForward,
    work_per_fold: usize,
}

impl Pending {
    fn status(&self) -> JobStatus {
        let completed_folds = self.evaluation.completed_folds();
        JobStatus {
            phase: if completed_folds == 0 {
                Phase::Queued
            } else {
                Phase::Running
            },
            completed_folds,
            total_folds: self.folds.len(),
        }
    }
}

enum Terminal {
    Completed(Box<Report>),
    Cancelled(JobStatus),
}

/// Owns the data independently of progress observers. Terminal entries remain
/// queryable by ID until forgotten, applying backpressure at the resident limit.
pub struct ResearchJobs {
    limits: Limits,
    last_id: u64,
    pending_work: usize,
    pending: VecDeque<Pending>,
    terminal: BTreeMap<JobId, Terminal>,
}

impl ResearchJobs {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            last_id: 0,
            pending_work: 0,
            pending: VecDeque::new(),
            terminal: BTreeMap::new(),
        }
    }

    /// Takes ownership of the dataset and snapshots the (borrowed) fold list.
    /// Quotas are checked before input validation or allocation by the owner.
    pub fn submit(&mut self, mut data: Dataset, plan: Plan<'_>) -> Result<JobId, SubmitError> {
        let quota = SubmitError::Quota;
        if self.pending.len() + self.terminal.len() >= self.limits.max_resident_jobs {
            return Err(quota(Quota::ResidentJobs));
        }
        if self.pending.len() >= self.limits.max_pending_jobs {
            return Err(quota(Quota::PendingJobs));
        }
        if data.examples.len() > self.limits.max_examples_per_job {
            return Err(quota(Quota::Examples));
        }
        if plan.folds.len() > self.limits.max_folds_per_job {
            return Err(quota(Quota::Folds));
        }
        if identifier_bytes(&data)
            .is_none_or(|bytes| bytes > self.limits.max_identifier_bytes_per_job)
        {
            return Err(quota(Quota::IdentifierBytes));
        }
        let work_per_fold = data
            .examples
            .len()
            .checked_add(1)
            .ok_or(quota(Quota::Work))?;
        let pending_work = work_per_fold
            .checked_mul(plan.folds.len())
            .and_then(|work| self.pending_work.checked_add(work))
            .filter(|&work| work <= self.limits.max_pending_work)
            .ok_or(quota(Quota::Work))?;
        let next_id = self
            .last_id
            .checked_add(1)
            .ok_or(SubmitError::IdExhausted)?;
        let evaluation = WalkForward::start(&data, plan).map_err(SubmitError::Invalid)?;
        let id = JobId(next_id);
        // A caller's spare example capacity must not bypass the resident bound.
        data.examples = data.examples.into_boxed_slice().into_vec();
        self.pending.push_back(Pending {
            id,
            data,
            folds: plan.folds.into(),
            evaluation,
            work_per_fold,
        });
        self.last_id = next_id;
        self.pending_work = pending_work;
        Ok(id)
    }

    /// Executes one fold of the oldest pending job and returns its ID.
    /// A report becomes visible only after its last fold.
    pub fn advance(&mut self) -> Option<JobId> {
        let pending = self.pending.front_mut()?;
        let index = pending.evaluation.completed_folds();
        pending
            .evaluation
            .advance(&pending.data, pending.folds[index]);
        self.pending_work -= pending.work_per_fold;
        let id = pending.id;
        if index + 1 == pending.folds.len() {
            let done = self.pending.pop_front().expect("the last fold just ran");
            let report = done.evaluation.finish(&done.data);
            self.terminal
                .insert(id, Terminal::Completed(Box::new(report)));
        }
        Some(id)
    }

    pub fn status(&self, id: JobId) -> Option<JobStatus> {
        match self.terminal.get(&id) {
            Some(Terminal::Completed(report)) => Some(JobStatus {
                phase: Phase::Completed,
                completed_folds: report.folds.len(),
                total_folds: report.folds.len(),
            }),
            Some(Terminal::Cancelled(status)) => Some(*status),
            None => self
                .pending
                .iter()
                .find(|job| job.id == id)
                .map(Pending::status),
        }
    }

    pub fn report(&self, id: JobId) -> Option<&Report> {
        match self.terminal.get(&id) {
            Some(Terminal::Completed(report)) => Some(report),
            _ => None,
        }
    }

    /// Drops the input and partial evaluation immediately. Returns false if not
    /// pending; in particular a late cancel cannot alter a completed report.
    pub fn cancel(&mut self, id: JobId) -> bool {
        let Some(index) = self.pending.iter().position(|job| job.id == id) else {
            return false;
        };
        let job = self
            .pending
            .remove(index)
            .expect("pending job index exists");
        let mut status = job.status();
        self.pending_work -= (status.total_folds - status.completed_folds) * job.work_per_fold;
        status.phase = Phase::Cancelled;
        self.terminal.insert(id, Terminal::Cancelled(status));
        true
    }

    /// Releases the resident slot of a completed or cancelled job.
    pub fn forget(&mut self, id: JobId) -> bool {
        self.terminal.remove(&id).is_some()
    }
}

fn identifier_bytes(data: &Dataset) -> Option<usize> {
    let Dataset {
        scope,
        revision,
        covered_until: _,
        examples: _,
    } = data;
    let Scope {
        target,
        timeframe,
        calendar_revision,
        regime,
        definition,
    } = scope;
    let bytes = [revision, timeframe, calendar_revision, regime]
        .map(String::capacity)
        .into_iter()
        .chain(series_key_bytes(target))
        .try_fold(0, usize::checked_add)?;
    match definition {
        Definition::EmaTest(_) => Some(bytes),
        Definition::MacroLeadLag(MacroRule {
            factor,
            factor_change: _,
            target_change: _,
            lag: _,
            max_age: _,
            target_span: _,
            threshold: _,
            inverse: _,
        }) => series_key_bytes(factor)
            .into_iter()
            .try_fold(bytes, usize::checked_add),
        Definition::Positioning(PositioningRule {
            family,
            cohort: _,
            lookback_seconds: _,
            max_age_seconds: _,
            target_span: _,
            target_change: _,
            threshold: _,
            inverse: _,
        })
        | Definition::PositioningStudy(PositioningStudyRule {
            positioning:
                PositioningRule {
                    family,
                    cohort: _,
                    lookback_seconds: _,
                    max_age_seconds: _,
                    target_span: _,
                    target_change: _,
                    threshold: _,
                    inverse: _,
                },
            period: _,
        }) => bytes.checked_add(family.as_str().len()),
    }
}

fn series_key_bytes(key: &SeriesKey) -> [usize; 3] {
    let SeriesKey {
        instrument,
        series,
        lineage,
    } = key;
    [instrument, series, lineage].map(String::capacity)
}
