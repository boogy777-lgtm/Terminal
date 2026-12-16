//! Single-owner staged activation over a bounded, in-memory input history.
//!
//! The history is retained from the beginning: once full, ingress is rejected
//! before evaluation rather than silently losing the ability to replay.
mod journal;
mod plan;

pub use journal::RecordedGraph;

use crate::{declarative::Group, vec_bytes, Error};
use plan::Generation;
use std::mem::size_of;
use terminal_graph::{Admission, BoundIdentity, Mode, Registry, SeriesBinding, TriggerId, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigActivated {
    pub previous: u64,
    pub generation: u64,
    /// Last actual input sequence at the activation boundary.
    pub through: Option<u64>,
    pub plan_hash: u64,
}

/// Impact of replacing the entire bound instance, without candidate values.
#[derive(Clone, Copy, Debug)]
pub struct Preparation<'a> {
    pub owner: BoundIdentity<'a>,
    pub bindings: &'a [SeriesBinding<'a>],
    pub generation: u64,
    pub plan_hash: u64,
    pub outputs: usize,
    /// Candidate group metadata, if this is a group document.
    pub group: Option<&'a Group>,
    /// Maximum declared local node warmup, not a dynamic readiness indicator.
    pub warmup_events: usize,
    pub remaining: usize,
    /// Current target input sequence, which can advance during preparation.
    pub through: Option<u64>,
    pub allocated_bytes: usize,
}

/// Exact external input keys and declared transitive warmup for one snapshot
/// value. Warmup is only a lower bound; a missing value remains authoritative.
#[derive(Debug, PartialEq, Eq)]
pub struct OutputDependencies<'a> {
    pub inputs: Vec<&'a str>,
    pub warmup_events: usize,
}

#[derive(Clone, Copy)]
struct Step {
    trigger: TriggerId,
    sequence: u64,
    time: i64,
    revision: u64,
    offset: usize,
    len: usize,
}

struct Candidate {
    generation: Generation,
    replayed: usize,
}

fn replay_bytes(history: &Vec<Step>, values: &Vec<Value>) -> Option<usize> {
    vec_bytes(history)?.checked_add(vec_bytes(values)?)
}

/// In-process owner; configuration and providers are borrowed and immutable.
/// Snapshots expose only the active generation. No persistence is implied.
pub struct BoundGraph<'a> {
    registry: &'a Registry,
    owner: BoundIdentity<'a>,
    bindings: &'a [SeriesBinding<'a>],
    capabilities: &'a [&'a str],
    budget: usize,
    capacity: usize,
    active: Generation,
    previous: Option<Box<[u8]>>,
    candidate: Option<Candidate>,
    history: Vec<Step>,
    values: Vec<Value>,
    last_activation: Option<ConfigActivated>,
}

impl<'a> BoundGraph<'a> {
    pub fn open(
        registry: &'a Registry,
        owner: BoundIdentity<'a>,
        bindings: &'a [SeriesBinding<'a>],
        capabilities: &'a [&'a str],
        document: &[u8],
        capacity: usize,
        budget: usize,
    ) -> Result<Self, Error> {
        if !(1..=super::MAX_EVENTS).contains(&capacity) || bindings.len() > super::MAX_INPUTS {
            return Err(Error::Capacity("graph history or input limit"));
        }
        let value_count = capacity
            .checked_mul(bindings.len())
            .ok_or(Error::Capacity("graph history size overflow"))?;
        let minimum = capacity
            .checked_mul(size_of::<Step>())
            .and_then(|n| value_count.checked_mul(size_of::<Value>())?.checked_add(n))
            .ok_or(Error::Capacity("graph history size overflow"))?;
        if minimum > budget {
            return Err(Error::Capacity("graph owner budget"));
        }
        let mut history = Vec::new();
        history
            .try_reserve_exact(capacity)
            .map_err(|_| Error::Capacity("graph history allocation"))?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(value_count)
            .map_err(|_| Error::Capacity("graph values allocation"))?;
        let replay_buffer_bytes = replay_bytes(&history, &values)
            .ok_or(Error::Capacity("graph history size overflow"))?;
        let active = Generation::compile(
            registry,
            owner,
            bindings,
            capabilities,
            document,
            None,
            Admission {
                replay_buffer_bytes,
                ..Admission::new(budget)
            },
        )?;
        active.check_history(capacity)?;
        Ok(Self {
            registry,
            owner,
            bindings,
            capabilities,
            budget,
            capacity,
            active,
            previous: None,
            candidate: None,
            history,
            values,
            last_activation: None,
        })
    }

    pub fn trigger_id(&self, name: &str) -> Option<TriggerId> {
        self.active.trigger_id(name)
    }

    pub fn generation(&self) -> u64 {
        self.active.plan.generation()
    }

    pub fn snapshot(&self) -> terminal_graph::Snapshot<'_> {
        self.active.plan.snapshot()
    }

    /// Cold query in the same flattened order as `snapshot().values`.
    /// Input keys are unique and follow graph input declaration order.
    pub fn output_dependencies(&self) -> Result<Vec<OutputDependencies<'_>>, Error> {
        self.active.output_dependencies(self.bindings)
    }

    pub fn plan_hash(&self) -> u64 {
        self.active.plan.plan_hash()
    }

    /// Metadata for the active group, if any.
    pub fn group(&self) -> Option<&Group> {
        self.active.group.as_ref()
    }

    /// Maximum declared local node warmup, not a dynamic readiness indicator.
    pub fn warmup_events(&self) -> usize {
        self.active.warmup_events
    }

    /// Metadata for the pending replacement, not its uncommitted snapshot.
    pub fn preparation(&self) -> Option<Preparation<'_>> {
        let candidate = self.candidate.as_ref()?;
        Some(Preparation {
            owner: self.owner,
            bindings: self.bindings,
            generation: candidate.generation.plan.generation(),
            plan_hash: candidate.generation.plan.plan_hash(),
            outputs: candidate.generation.plan.snapshot().values.len(),
            group: candidate.generation.group.as_ref(),
            warmup_events: candidate.generation.warmup_events,
            remaining: self.history.len() - candidate.replayed,
            through: self.history.last().map(|step| step.sequence),
            allocated_bytes: self.allocated_bytes(),
        })
    }

    fn active_bytes(&self) -> Option<usize> {
        self.active
            .allocated_bytes()
            .checked_add(self.previous.as_ref().map_or(0, |doc| doc.len()))
    }

    /// Retained owned allocation bytes, excluding allocator metadata and borrows.
    pub fn allocated_bytes(&self) -> usize {
        self.active_bytes().expect("admitted active size")
            + self
                .candidate
                .as_ref()
                .map_or(0, |candidate| candidate.generation.allocated_bytes())
            + replay_bytes(&self.history, &self.values).expect("admitted history size")
    }

    pub fn push(
        &mut self,
        trigger: TriggerId,
        sequence: u64,
        time: i64,
        revision: u64,
        values: &[Value],
    ) -> Result<(), Error> {
        self.ingest(trigger, sequence, time, revision, values, Mode::Live)
    }

    /// Ingest an input through the same admission and history path as live data,
    /// marking the resulting snapshot as replay.
    pub fn replay_step(
        &mut self,
        trigger: TriggerId,
        sequence: u64,
        time: i64,
        revision: u64,
        values: &[Value],
    ) -> Result<(), Error> {
        self.ingest(trigger, sequence, time, revision, values, Mode::Replay)
    }

    fn ingest(
        &mut self,
        trigger: TriggerId,
        sequence: u64,
        time: i64,
        revision: u64,
        values: &[Value],
        mode: Mode,
    ) -> Result<(), Error> {
        if self.history.len() == self.capacity || values.len() > self.bindings.len() {
            return Err(Error::Capacity("graph history or input limit"));
        }
        self.active
            .step(trigger, sequence, time, revision, values, mode)?;
        let offset = self.values.len();
        self.values.extend_from_slice(values);
        self.history.push(Step {
            trigger,
            sequence,
            time,
            revision,
            offset,
            len: values.len(),
        });
        Ok(())
    }

    fn check_prepare(&self, expected: u64) -> Result<u64, Error> {
        if self.generation() != expected {
            return Err(Error::Conflict("stale graph generation".into()));
        }
        if self.candidate.is_some() {
            return Err(Error::Conflict("graph candidate already pending".into()));
        }
        expected
            .checked_add(1)
            .ok_or(Error::Capacity("graph generation overflow"))
    }

    fn compile_candidate(
        &self,
        document: &[u8],
        forced_generation: Option<u64>,
        next: u64,
    ) -> Result<Candidate, Error> {
        let admission = Admission {
            active_bytes: self
                .active_bytes()
                .ok_or(Error::Capacity("graph owner size overflow"))?,
            replay_buffer_bytes: replay_bytes(&self.history, &self.values)
                .ok_or(Error::Capacity("graph history size overflow"))?,
            ..Admission::new(self.budget)
        };
        let generation = Generation::compile(
            self.registry,
            self.owner,
            self.bindings,
            self.capabilities,
            document,
            forced_generation,
            admission,
        )?;
        if generation.plan.generation() != next {
            return Err(Error::Conflict("candidate generation must be next".into()));
        }
        generation.check_history(self.capacity)?;
        if !self.active.same_layout(&generation) {
            return Err(Error::Invalid("candidate changes graph input layout"));
        }
        match (&self.active.group, &generation.group) {
            (None, None) => {}
            (Some(active), Some(candidate)) => {
                if active.members.len() != candidate.members.len()
                    || !active
                        .members
                        .iter()
                        .zip(candidate.members.iter())
                        .all(|(left, right)| left.id == right.id && left.series == right.series)
                {
                    return Err(Error::Invalid("candidate changes graph group members"));
                }
                if active == candidate {
                    return Err(Error::Invalid("candidate has no group analysis change"));
                }
            }
            _ => return Err(Error::Invalid("candidate changes graph group kind")),
        }
        Ok(Candidate {
            generation,
            replayed: 0,
        })
    }

    pub fn prepare(&mut self, expected: u64, document: &[u8]) -> Result<(), Error> {
        let next = self.check_prepare(expected)?;
        self.candidate = Some(self.compile_candidate(document, None, next)?);
        Ok(())
    }

    /// Recompile the previous document with a new generation and replay it.
    pub fn prepare_rollback(&mut self, expected: u64) -> Result<(), Error> {
        let next = self.check_prepare(expected)?;
        let document = self
            .previous
            .as_deref()
            .ok_or(Error::Invalid("no previous graph document"))?;
        self.candidate = Some(self.compile_candidate(document, Some(next), next)?);
        Ok(())
    }

    /// Replay at most `max_steps`; return the number still outstanding.
    pub fn catch_up(&mut self, max_steps: usize) -> Result<usize, Error> {
        let candidate = self
            .candidate
            .as_mut()
            .ok_or(Error::Invalid("no graph candidate"))?;
        let end = candidate
            .replayed
            .saturating_add(max_steps)
            .min(self.history.len());
        while candidate.replayed < end {
            let step = self.history[candidate.replayed];
            let values = &self.values[step.offset..step.offset + step.len];
            if let Err(error) = candidate.generation.step(
                step.trigger,
                step.sequence,
                step.time,
                step.revision,
                values,
                Mode::Replay,
            ) {
                self.candidate = None;
                return Err(error);
            }
            candidate.replayed += 1;
        }
        Ok(self.history.len() - candidate.replayed)
    }

    /// Switch only when the candidate has reached the current input boundary.
    pub fn activate(&mut self, expected: u64) -> Result<ConfigActivated, Error> {
        self.activate_with(expected, |_, _| Ok(()))
    }

    fn activate_with(
        &mut self,
        expected: u64,
        commit: impl FnOnce(ConfigActivated, &Generation) -> Result<(), Error>,
    ) -> Result<ConfigActivated, Error> {
        if self.generation() != expected {
            return Err(Error::Conflict("stale graph generation".into()));
        }
        let candidate = self
            .candidate
            .as_ref()
            .ok_or(Error::Invalid("no graph candidate"))?;
        let through = self.history.last().map(|step| step.sequence);
        if candidate.replayed != self.history.len()
            || candidate
                .generation
                .plan
                .snapshot()
                .context
                .map(|c| c.sequence)
                != through
            || self.active.plan.snapshot().context.map(|c| c.sequence) != through
        {
            return Err(Error::Conflict("graph candidate has not caught up".into()));
        }
        let activation = ConfigActivated {
            previous: expected,
            generation: candidate.generation.plan.generation(),
            through,
            plan_hash: candidate.generation.plan.plan_hash(),
        };
        commit(activation, &candidate.generation)?;
        let candidate = self.candidate.take().expect("candidate checked above");
        let old = std::mem::replace(&mut self.active, candidate.generation);
        self.previous = Some(old.document);
        self.last_activation = Some(activation);
        Ok(activation)
    }

    pub fn cancel(&mut self) {
        self.candidate = None;
    }

    pub fn last_activation(&self) -> Option<ConfigActivated> {
        self.last_activation
    }
}
