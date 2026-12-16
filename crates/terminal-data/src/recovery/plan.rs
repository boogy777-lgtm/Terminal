//! Bounded, read-only recovery planning from independently supplied schedules.
use super::{eligible_checkpoint, planned_ranges, Checkpoint};
use crate::{
    catalog::{admit_provider_range, AdmissionError},
    coverage::{GapKind, HistoryCoverage, HistoryRequest},
    identity::{catalog::Catalog, Adjustment, Label, TimeRange, Versioned},
};
use std::{num::NonZeroUsize, ops::Range};

pub const MAX_INPUTS: usize = 64;
pub const MAX_SLOTS: usize = 65_536;
pub const MAX_EVIDENCE: usize = 262_144;

pub struct Dependency<'a> {
    pub desired: &'a HistoryRequest,
    pub warmup_bars: usize,
    /// Must fingerprint the full stream scope, including connection, stream and
    /// mapping version, as well as the model and its exact seed policy.
    /// Checkpoint stores the route epoch but not those other scope fields.
    pub state_key: &'a Label,
    pub checkpoints: &'a [Checkpoint],
}

pub struct Evidence<'a> {
    pub catalog: &'a Catalog,
    pub symbol: &'a Label,
    pub calendar: &'a Versioned,
    pub adjustment: &'a Adjustment,
    pub previous: &'a [HistoryCoverage],
    pub interrupted_slot: Option<i64>,
    pub correction_bars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputPlan<'a> {
    desired: &'a HistoryRequest,
    pub checkpoint: Option<&'a Checkpoint>,
    batches: Vec<Range<usize>>,
    pub warmup_bars: usize,
}

impl InputPlan<'_> {
    /// Materialize only the requested page as it is consumed.
    pub fn batches(
        &self,
    ) -> impl ExactSizeIterator<Item = HistoryRequest> + DoubleEndedIterator + '_ {
        self.batches.iter().map(|range| {
            let slots = &self.desired.slots()[range.clone()];
            let bounds = TimeRange::new(slots[0].start(), slots[slots.len() - 1].end())
                .expect("nonempty scheduled page");
            HistoryRequest::new(
                self.desired.series().clone(),
                self.desired.scope().clone(),
                bounds,
                slots.to_vec(),
            )
            .expect("subset of a valid schedule")
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan<'a> {
    inputs: Vec<InputPlan<'a>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub index: usize,
    pub kind: ErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    TooManyInputs,
    LimitExceeded,
    Admission(AdmissionError),
    MetadataMismatch,
    EmptySchedule,
    InvalidInterruptedSlot,
    InsufficientWarmup,
}

impl<'a> Plan<'a> {
    pub fn inputs(&self) -> &[InputPlan<'a>] {
        &self.inputs
    }

    pub fn build(
        inputs: &[(Dependency<'a>, Evidence<'_>)],
        max_batch_slots: NonZeroUsize,
    ) -> Result<Self, Error> {
        if inputs.len() > MAX_INPUTS {
            return Err(Error {
                index: MAX_INPUTS,
                kind: ErrorKind::TooManyInputs,
            });
        }
        let mut slots_total = 0usize;
        let mut evidence_total = 0usize;
        // Check all inputs and budgets before creating any plans.
        for (index, (dep, ev)) in inputs.iter().enumerate() {
            let fail = |kind| Error { index, kind };
            slots_total = slots_total
                .checked_add(dep.desired.slots().len())
                .filter(|&n| n <= MAX_SLOTS)
                .ok_or_else(|| fail(ErrorKind::LimitExceeded))?;
            evidence_total = evidence_total
                .checked_add(ev.previous.len())
                .and_then(|n| n.checked_add(dep.checkpoints.len()))
                .ok_or_else(|| fail(ErrorKind::LimitExceeded))?;
            for coverage in ev.previous {
                evidence_total = evidence_total
                    .checked_add(coverage.verified_slots.len())
                    .and_then(|n| n.checked_add(coverage.gaps.len()))
                    .filter(|&n| n <= MAX_EVIDENCE)
                    .ok_or_else(|| fail(ErrorKind::LimitExceeded))?;
            }
            if evidence_total > MAX_EVIDENCE {
                return Err(fail(ErrorKind::LimitExceeded));
            }
            let desired = dep.desired;
            if desired.slots().is_empty() {
                return Err(fail(ErrorKind::EmptySchedule));
            }
            if desired.series().shape.calendar.as_ref() != Some(ev.calendar)
                || &desired.series().shape.adjustment != ev.adjustment
            {
                return Err(fail(ErrorKind::MetadataMismatch));
            }
            admit_provider_range(
                ev.catalog,
                desired.series(),
                desired.scope(),
                ev.symbol,
                desired.range(),
            )
            .map_err(|e| fail(ErrorKind::Admission(e)))?;
            if ev
                .interrupted_slot
                .is_some_and(|s| desired.slot_at(s).is_none())
            {
                return Err(fail(ErrorKind::InvalidInterruptedSlot));
            }
        }
        let mut plans = Vec::with_capacity(inputs.len());
        for (index, (dep, ev)) in inputs.iter().enumerate() {
            let fail = |kind| Error { index, kind };
            let desired = dep.desired;
            let slots = desired.slots();
            let mut verified = vec![false; slots.len()];
            let mut gaps = vec![false; slots.len()];
            // For each request start, retain the furthest exclusive end.
            let mut requested_until = vec![0usize; slots.len()];
            for coverage in ev
                .previous
                .iter()
                .filter(|c| c.series == *desired.series() && c.scope == *desired.scope())
            {
                if coverage.pagination.is_some() {
                    let from = slots.partition_point(|s| s.start() < coverage.requested.start());
                    let to = slots.partition_point(|s| s.end() <= coverage.requested.end());
                    if from < to {
                        requested_until[from] = requested_until[from].max(to);
                    }
                    for slot in &coverage.verified_slots {
                        if coverage.requested.contains(*slot) {
                            if let Some(i) = slot_index(slots, *slot) {
                                verified[i] = true;
                            }
                        }
                    }
                }
                for (slot, kind) in &coverage.gaps {
                    if coverage.requested.contains(*slot)
                        && (coverage.pagination.is_some() || *kind == GapKind::ProvisionalBar)
                    {
                        if let Some(i) = slot_index(slots, *slot) {
                            gaps[i] = true;
                        }
                    }
                }
            }
            let mut confirmed_end = 0;
            for i in 0..slots.len() {
                confirmed_end = confirmed_end.max(requested_until[i]);
                if i < confirmed_end && !verified[i] {
                    gaps[i] = true;
                }
                if gaps[i] {
                    verified[i] = false;
                }
            }
            let correction = (ev.correction_bars > 0)
                .then(|| slots[slots.len().saturating_sub(ev.correction_bars)].start());
            let change = gaps
                .iter()
                .position(|v| *v)
                .map(|i| slots[i].start())
                .into_iter()
                .chain(correction)
                .chain(ev.interrupted_slot)
                .min();
            let checkpoint = eligible_checkpoint(
                dep.checkpoints,
                dep.state_key,
                desired.series(),
                desired.scope().epoch,
                change,
                |c| desired.slot_at(c.applied_through).is_some(),
            );
            if checkpoint.is_none() && slots.len() < dep.warmup_bars {
                return Err(fail(ErrorKind::InsufficientWarmup));
            }
            let ranges = planned_ranges(slots, |i| {
                let slot = slots[i];
                (!verified[i]
                    || correction.is_some_and(|at| slot.end() > at)
                    || ev.interrupted_slot == Some(slot.start()))
                    && checkpoint.is_none_or(|cp| slot.start() > cp.applied_through)
            });
            let mut batches = Vec::new();
            for range in ranges {
                let mut start = range.start;
                let end = range.end;
                while start < end {
                    // Each page advances by at least one previously unpaged
                    // slot, so batches across all inputs cannot exceed MAX_SLOTS.
                    let stop = start.saturating_add(max_batch_slots.get()).min(end);
                    batches.push(start..stop);
                    if stop == end {
                        break;
                    }
                    start = if max_batch_slots.get() == 1 {
                        stop
                    } else {
                        stop - 1
                    };
                }
            }
            plans.push(InputPlan {
                desired,
                checkpoint,
                batches,
                warmup_bars: if checkpoint.is_some() {
                    0
                } else {
                    dep.warmup_bars
                },
            });
        }
        Ok(Self { inputs: plans })
    }
}

fn slot_index(slots: &[TimeRange], slot: TimeRange) -> Option<usize> {
    slots
        .binary_search_by_key(&slot.start(), |s| s.start())
        .ok()
        .filter(|&i| slots[i] == slot)
}
