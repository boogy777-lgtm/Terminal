//! Single-owner admission for cooperative hosts. This module neither runs work nor stores results.
//!
//! Time is supplied by the host as monotonic ticks; call `advance` before making decisions.
//! A dispatched token must be completed exactly when the underlying work really stops, even
//! after cancellation. Dropping a future is not evidence that native work has stopped.
//! Reservations cover in-flight work, not memory retained by results after completion; the host
//! must account for persistent allocations separately and activate only `Completion::Publish`.

use std::collections::{BTreeMap, BTreeSet};

/// Admission limits for caller-provided metadata, measured in UTF-8 bytes and entries.
/// These apply before sorting, allocation, or a search for a compatible request.
pub const MAX_IDENTIFIER_BYTES: usize = 256;
pub const MAX_DEPENDENCIES: usize = 64;

/// Separate types prevent a resource's namespace and name from being accidentally interchanged.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ResourceKind(pub String);
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ResourceKey(pub String);

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Resource {
    pub kind: ResourceKind,
    pub key: ResourceKey,
    pub version: u64,
}

/// Generations are scheduler-wide, never reused, including after collection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ResourceId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Handle {
    pub resource: ResourceId,
    subscriber: u64,
}

/// Higher values are admitted first. Equal priorities use generation order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Priority {
    Research,
    Background,
    Active,
    Recovery,
    Control,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Resources {
    pub network: u64,
    pub cpu: u64,
    pub disk: u64,
    pub memory: u64,
}

impl Resources {
    fn fits(self, limit: Self) -> bool {
        self.network <= limit.network
            && self.cpu <= limit.cpu
            && self.disk <= limit.disk
            && self.memory <= limit.memory
    }

    fn add(self, other: Self) -> Option<Self> {
        Some(Self {
            network: self.network.checked_add(other.network)?,
            cpu: self.cpu.checked_add(other.cpu)?,
            disk: self.disk.checked_add(other.disk)?,
            memory: self.memory.checked_add(other.memory)?,
        })
    }

    fn sub(self, other: Self) -> Self {
        Self {
            network: self.network - other.network,
            cpu: self.cpu - other.cpu,
            disk: self.disk - other.disk,
            memory: self.memory - other.memory,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub resources: Resources,
    pub queued: usize,
    pub records: usize,
    pub subscribers: usize,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub resource: Resource,
    pub resources: Resources,
    pub dependencies: Vec<ResourceId>,
    pub priority: Priority,
    /// Absolute tick; equality is expired. `None` means no deadline.
    pub deadline: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Worker(u32),
    Dependency(ResourceId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Queued,
    Loading,
    Ready,
    Failed(Failure),
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Subscription {
    Active,
    Cancelled,
    Expired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Status {
    pub state: State,
    pub subscription: Subscription,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkToken {
    pub resource: ResourceId,
    attempt: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Work {
    pub token: WorkToken,
    pub resource: Resource,
    pub resources: Resources,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Completion {
    /// The completion was accepted; the host may publish a successful result for this generation.
    Publish,
    /// Work ended after retirement; the host must dispose of the result instead.
    Discard,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Incompatible,
    UnknownHandle,
    UnknownDependency,
    DuplicateDependency,
    IdentifierTooLong,
    TooManyDependencies,
    Capacity,
    TooLarge,
    Deadline,
    TimeWentBackwards,
    NotFailed,
    StaleCompletion,
    IdExhausted,
}

struct Subscriber {
    priority: Priority,
    deadline: Option<u64>,
    state: Subscription,
}

struct Job {
    resource: Resource,
    resources: Resources,
    dependencies: Box<[ResourceId]>,
    state: State,
    // Independent of public state: cancelled blocking work is still in flight.
    flight: Option<u64>,
    attempts: u64,
    subscribers: BTreeMap<u64, Subscriber>,
}

pub struct Scheduler {
    limits: Limits,
    used: Resources,
    now: u64,
    next_id: u64,
    next_subscriber: u64,
    jobs: BTreeMap<ResourceId, Job>,
}

impl Scheduler {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            used: Resources::default(),
            now: 0,
            next_id: 0,
            next_subscriber: 0,
            jobs: BTreeMap::new(),
        }
    }

    pub fn used(&self) -> Resources {
        self.used
    }

    pub fn record_count(&self) -> usize {
        self.jobs.len()
    }

    pub fn subscriber_count(&self) -> usize {
        self.jobs.values().map(|job| job.subscribers.len()).sum()
    }

    fn queued_count(&self) -> usize {
        self.jobs
            .values()
            .filter(|j| j.state == State::Queued)
            .count()
    }

    /// Compatible active requests share work; incompatible requests are rejected rather than
    /// silently attaching to a job with different costs or dependencies.
    pub fn request(&mut self, mut request: Request) -> Result<Handle, Error> {
        if request.resource.kind.0.len() > MAX_IDENTIFIER_BYTES
            || request.resource.key.0.len() > MAX_IDENTIFIER_BYTES
        {
            return Err(Error::IdentifierTooLong);
        }
        if request.dependencies.len() > MAX_DEPENDENCIES
            || request.dependencies.len() > self.limits.records
        {
            return Err(Error::TooManyDependencies);
        }
        if request
            .deadline
            .is_some_and(|deadline| deadline <= self.now)
        {
            return Err(Error::Deadline);
        }
        if !request.resources.fits(self.limits.resources) {
            return Err(Error::TooLarge);
        }
        request.dependencies.sort_unstable();
        if request.dependencies.windows(2).any(|w| w[0] == w[1]) {
            return Err(Error::DuplicateDependency);
        }
        if request.dependencies.iter().any(|id| {
            !self
                .jobs
                .get(id)
                .is_some_and(|j| j.state != State::Cancelled)
        }) {
            return Err(Error::UnknownDependency);
        }
        if self.subscriber_count() >= self.limits.subscribers {
            return Err(Error::Capacity);
        }
        let existing = self
            .jobs
            .iter()
            .find(|(_, j)| j.resource == request.resource && j.state != State::Cancelled);
        let id = if let Some((&id, job)) = existing {
            if job.resources != request.resources
                || job.dependencies.as_ref() != request.dependencies.as_slice()
            {
                return Err(Error::Incompatible);
            }
            id
        } else {
            if self.jobs.len() >= self.limits.records || self.queued_count() >= self.limits.queued {
                return Err(Error::Capacity);
            }
            ResourceId(self.next_id.checked_add(1).ok_or(Error::IdExhausted)?)
        };
        let subscriber = self
            .next_subscriber
            .checked_add(1)
            .ok_or(Error::IdExhausted)?;
        if !self.jobs.contains_key(&id) {
            self.next_id = id.0;
            // Caller allocations can be much larger than their lengths. Retain only the
            // validated content, not their spare capacities.
            request.resource.kind.0 = request.resource.kind.0.into_boxed_str().into_string();
            request.resource.key.0 = request.resource.key.0.into_boxed_str().into_string();
            self.jobs.insert(
                id,
                Job {
                    resource: request.resource,
                    resources: request.resources,
                    dependencies: request.dependencies.into_boxed_slice(),
                    state: State::Queued,
                    flight: None,
                    attempts: 0,
                    subscribers: BTreeMap::new(),
                },
            );
        }
        self.next_subscriber = subscriber;
        self.jobs
            .get_mut(&id)
            .expect("inserted or existing")
            .subscribers
            .insert(
                subscriber,
                Subscriber {
                    priority: request.priority,
                    deadline: request.deadline,
                    state: Subscription::Active,
                },
            );
        self.propagate();
        Ok(Handle {
            resource: id,
            subscriber,
        })
    }

    pub fn status(&self, handle: Handle) -> Result<Status, Error> {
        let job = self
            .jobs
            .get(&handle.resource)
            .ok_or(Error::UnknownHandle)?;
        let subscriber = job
            .subscribers
            .get(&handle.subscriber)
            .ok_or(Error::UnknownHandle)?;
        Ok(Status {
            state: job.state,
            subscription: subscriber.state,
        })
    }

    /// Poll from a cooperative worker via the owner, even after every handle has been released.
    /// This does not release the reservation or imply that the worker has stopped.
    pub fn is_cancelled(&self, token: WorkToken) -> Result<bool, Error> {
        let job = self
            .jobs
            .get(&token.resource)
            .ok_or(Error::StaleCompletion)?;
        if job.flight != Some(token.attempt) {
            return Err(Error::StaleCompletion);
        }
        Ok(job.state == State::Cancelled)
    }

    pub fn set_priority(&mut self, handle: Handle, priority: Priority) -> Result<(), Error> {
        let subscriber = self.subscriber_mut(handle)?;
        if subscriber.state != Subscription::Active {
            return Err(Error::UnknownHandle);
        }
        subscriber.priority = priority;
        Ok(())
    }

    fn subscriber_mut(&mut self, handle: Handle) -> Result<&mut Subscriber, Error> {
        self.jobs
            .get_mut(&handle.resource)
            .and_then(|job| job.subscribers.get_mut(&handle.subscriber))
            .ok_or(Error::UnknownHandle)
    }

    pub fn cancel(&mut self, handle: Handle) -> Result<(), Error> {
        let subscriber = self.subscriber_mut(handle)?;
        if subscriber.state == Subscription::Active {
            subscriber.state = Subscription::Cancelled;
        }
        self.propagate();
        Ok(())
    }

    /// Release is explicit even for cancelled/expired subscriptions; it bounds retained handles.
    pub fn release(&mut self, handle: Handle) -> Result<(), Error> {
        let job = self
            .jobs
            .get_mut(&handle.resource)
            .ok_or(Error::UnknownHandle)?;
        job.subscribers
            .remove(&handle.subscriber)
            .ok_or(Error::UnknownHandle)?;
        self.propagate();
        Ok(())
    }

    pub fn advance(&mut self, now: u64) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::TimeWentBackwards);
        }
        self.now = now;
        for job in self.jobs.values_mut() {
            for subscriber in job.subscribers.values_mut() {
                if subscriber.state == Subscription::Active
                    && subscriber.deadline.is_some_and(|deadline| deadline <= now)
                {
                    subscriber.state = Subscription::Expired;
                }
            }
        }
        self.propagate();
        Ok(())
    }

    /// Failed jobs never retry implicitly. Dependencies must themselves be retried if failed.
    pub fn retry(&mut self, handle: Handle) -> Result<(), Error> {
        if self.status(handle)?.subscription != Subscription::Active {
            return Err(Error::UnknownHandle);
        }
        if !matches!(self.status(handle)?.state, State::Failed(_)) {
            return Err(Error::NotFailed);
        }
        if self.queued_count() >= self.limits.queued {
            return Err(Error::Capacity);
        }
        self.jobs.get_mut(&handle.resource).expect("checked").state = State::Queued;
        self.propagate();
        Ok(())
    }

    /// Deterministically selects the highest-priority *fitting* ready job, so a large or
    /// blocked job does not prevent independent work. Priorities flow to prerequisites.
    /// Research waits while effective recovery or control work is queued or loading.
    pub fn dispatch(&mut self) -> Option<Work> {
        self.propagate();
        let mut priorities = BTreeMap::<ResourceId, Priority>::new();
        for (&id, job) in &self.jobs {
            if let Some(p) = job
                .subscribers
                .values()
                .filter(|s| s.state == Subscription::Active)
                .map(|s| s.priority)
                .max()
            {
                priorities.insert(id, p);
            }
        }
        // Edges point to older generations, so reverse generation order is topological.
        for (&id, job) in self.jobs.iter().rev() {
            if let Some(&p) = priorities.get(&id) {
                if matches!(job.state, State::Queued | State::Loading | State::Ready) {
                    for dep in job.dependencies.iter() {
                        priorities
                            .entry(*dep)
                            .and_modify(|v| *v = (*v).max(p))
                            .or_insert(p);
                    }
                }
            }
        }
        let urgent = self.jobs.iter().any(|(id, job)| {
            matches!(job.state, State::Queued | State::Loading)
                && priorities.get(id).is_some_and(|p| *p >= Priority::Recovery)
        });
        let selected = self
            .jobs
            .iter()
            .filter(|(id, job)| {
                job.state == State::Queued
                    && priorities.contains_key(id)
                    && (!urgent || priorities[id] != Priority::Research)
                    && job
                        .dependencies
                        .iter()
                        .all(|dep| self.jobs.get(dep).is_some_and(|j| j.state == State::Ready))
                    && self
                        .used
                        .add(job.resources)
                        .is_some_and(|sum| sum.fits(self.limits.resources))
                    && job.attempts < u64::MAX
            })
            .max_by(|(a_id, _), (b_id, _)| {
                priorities[a_id]
                    .cmp(&priorities[b_id])
                    .then_with(|| b_id.cmp(a_id))
            })
            .map(|(&id, _)| id)?;
        let job = self.jobs.get_mut(&selected).expect("selected");
        job.attempts += 1;
        job.flight = Some(job.attempts);
        job.state = State::Loading;
        self.used = self.used.add(job.resources).expect("checked admission");
        Some(Work {
            token: WorkToken {
                resource: selected,
                attempt: job.attempts,
            },
            resource: job.resource.clone(),
            resources: job.resources,
        })
    }

    /// Completion is the only operation that releases an in-flight reservation.
    pub fn complete(
        &mut self,
        token: WorkToken,
        result: Result<(), u32>,
    ) -> Result<Completion, Error> {
        let job = self
            .jobs
            .get_mut(&token.resource)
            .ok_or(Error::StaleCompletion)?;
        if job.flight != Some(token.attempt) {
            return Err(Error::StaleCompletion);
        }
        job.flight = None;
        self.used = self.used.sub(job.resources);
        let disposition = if job.state == State::Loading {
            job.state = match result {
                Ok(()) => State::Ready,
                Err(code) => State::Failed(Failure::Worker(code)),
            };
            Completion::Publish
        } else {
            Completion::Discard
        };
        self.propagate();
        Ok(disposition)
    }

    /// Bounded disposal: only detached, physically finished records can be removed.
    /// The caller can repeat this with a small limit to avoid a long pause.
    pub fn collect(&mut self, limit: usize) -> usize {
        let ids: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, job)| {
                job.state == State::Cancelled && job.flight.is_none() && job.subscribers.is_empty()
            })
            .take(limit)
            .map(|(&id, _)| id)
            .collect();
        let count = ids.len();
        for id in ids {
            self.jobs.remove(&id);
        }
        count
    }

    // Every prerequisite reachable from an active subscriber stays pinned, including through
    // failed jobs: a later explicit retry must still find its previously ready siblings.
    // Expiring/releasing the last root unpins the whole graph, even if a failed node intervenes.
    fn propagate(&mut self) {
        let mut live = BTreeSet::new();
        let mut pending: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, job)| {
                job.subscribers
                    .values()
                    .any(|s| s.state == Subscription::Active)
            })
            .map(|(&id, _)| id)
            .collect();
        while let Some(id) = pending.pop() {
            if live.insert(id) {
                if let Some(job) = self.jobs.get(&id) {
                    pending.extend(job.dependencies.iter().copied());
                }
            }
        }
        loop {
            let mut changes = Vec::new();
            for (&id, job) in &self.jobs {
                if job.state == State::Cancelled {
                    continue;
                }
                if !live.contains(&id) {
                    changes.push((id, State::Cancelled));
                } else if job.state == State::Queued {
                    if let Some(&dep) = job.dependencies.iter().find(|dep| {
                        self.jobs
                            .get(dep)
                            .is_none_or(|j| matches!(j.state, State::Failed(_) | State::Cancelled))
                    }) {
                        changes.push((id, State::Failed(Failure::Dependency(dep))));
                    }
                }
            }
            if changes.is_empty() {
                break;
            }
            for (id, state) in changes {
                self.jobs.get_mut(&id).expect("present").state = state;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitted_metadata_does_not_retain_caller_spare_capacity() {
        let mut scheduler = Scheduler::new(Limits {
            resources: Resources::default(),
            queued: 2,
            records: 2,
            subscribers: 2,
        });
        let mut kind = String::with_capacity(1_000_000);
        kind.push('k');
        let mut key = String::with_capacity(1_000_000);
        key.push('x');
        let prerequisite = scheduler
            .request(Request {
                resource: Resource {
                    kind: ResourceKind("k".into()),
                    key: ResourceKey("prerequisite".into()),
                    version: 1,
                },
                resources: Resources::default(),
                dependencies: Vec::new(),
                priority: Priority::Active,
                deadline: None,
            })
            .unwrap();
        let mut dependencies = Vec::with_capacity(1_000_000);
        dependencies.push(prerequisite.resource);
        let handle = scheduler
            .request(Request {
                resource: Resource {
                    kind: ResourceKind(kind),
                    key: ResourceKey(key),
                    version: 1,
                },
                resources: Resources::default(),
                dependencies,
                priority: Priority::Active,
                deadline: None,
            })
            .unwrap();
        let job = &scheduler.jobs[&handle.resource];
        assert_eq!(job.resource.kind.0.capacity(), job.resource.kind.0.len());
        assert_eq!(job.resource.key.0.capacity(), job.resource.key.0.len());
        assert_eq!(job.dependencies.as_ref(), &[prerequisite.resource]);
        assert_eq!(
            std::mem::size_of_val(job.dependencies.as_ref()),
            std::mem::size_of::<ResourceId>()
        );
    }
}
