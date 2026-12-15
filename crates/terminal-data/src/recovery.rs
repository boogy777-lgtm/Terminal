use crate::{
    coverage::{Backfill, HistoryCoverage, HistoryRequest},
    identity::*,
    provider::*,
    route::{compare_overlap, Overlap, RouteError},
};
use std::{
    cmp::Ordering,
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionPolicy {
    NativeOnly,
    /// Use a later observation only for explicitly authoritative rereads of the
    /// same native row. Do not select this for reordered push events.
    AuthoritativeRefetch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionError {
    WrongScope,
    InvalidCandle,
    ConflictingRevision,
    FinalityRegression,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionEffect {
    Inserted,
    Duplicate,
    Older,
    ProvenanceOnly,
    ReplayFrom(i64),
}

/// Source-local revisions. Replacements retain previous observations for
/// as-of reconstruction; the authoritative latest view can drive replay.
#[derive(Debug, Clone)]
pub struct CandleLedger {
    series: SeriesId,
    scope: StreamScope,
    versions: BTreeMap<i64, Versions>,
}

#[derive(Debug, Clone)]
struct Versions {
    records: Vec<Candle>,
    observed_through: i64,
}

impl CandleLedger {
    pub fn new(series: SeriesId, scope: StreamScope) -> Self {
        Self {
            series,
            scope,
            versions: BTreeMap::new(),
        }
    }
    pub fn record(
        &mut self,
        series: &SeriesId,
        bar: Candle,
        policy: RevisionPolicy,
    ) -> Result<RevisionEffect, RevisionError> {
        if series != &self.series || bar.provenance.scope != self.scope {
            return Err(RevisionError::WrongScope);
        }
        if !bar.values.valid() {
            return Err(RevisionError::InvalidCandle);
        }
        let at = bar.slot.start();
        let out_of_order = self
            .versions
            .last_key_value()
            .is_some_and(|(&latest, _)| at < latest);
        let versions = match self.versions.entry(at) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let effect = if out_of_order {
                    RevisionEffect::ReplayFrom(at)
                } else {
                    RevisionEffect::Inserted
                };
                entry.insert(Versions {
                    observed_through: bar.provenance.observed_at,
                    records: vec![bar],
                });
                return Ok(effect);
            }
        };
        let old = versions.records.last().expect("nonempty revision history");
        if old.same_delivery(&bar) {
            versions.observed_through = versions.observed_through.max(bar.provenance.observed_at);
            return Ok(RevisionEffect::Duplicate);
        }
        if old.slot != bar.slot || old.provenance.native_id != bar.provenance.native_id {
            return Err(RevisionError::ConflictingRevision);
        }
        let order = match (
            bar.provenance.native_revision,
            old.provenance.native_revision,
        ) {
            (Some(a), Some(b)) => a.cmp(&b),
            (None, None) if policy == RevisionPolicy::AuthoritativeRefetch => {
                bar.provenance.observed_at.cmp(&versions.observed_through)
            }
            _ => Ordering::Equal,
        };
        // A provisional bar may close without a native revision change, but
        // only an authoritative reread may assert that newer observation.
        let same_revision_close = order == Ordering::Equal
            && policy == RevisionPolicy::AuthoritativeRefetch
            && old.finality == Finality::Provisional
            && bar.finality == Finality::Final
            && bar.provenance.native_revision == old.provenance.native_revision
            && bar.provenance.observed_at > versions.observed_through;
        if order == Ordering::Less {
            return Ok(RevisionEffect::Older);
        }
        if order == Ordering::Equal && !same_revision_close {
            return Err(RevisionError::ConflictingRevision);
        }
        if old.finality == Finality::Final && bar.finality == Finality::Provisional {
            return Err(RevisionError::FinalityRegression);
        }
        if bar.provenance.observed_at < versions.observed_through {
            return Err(RevisionError::ConflictingRevision);
        }
        let effect = if old.values == bar.values && old.finality == bar.finality {
            RevisionEffect::ProvenanceOnly
        } else {
            RevisionEffect::ReplayFrom(at)
        };
        versions.observed_through = bar.provenance.observed_at;
        versions.records.push(bar);
        Ok(effect)
    }
    pub fn latest(&self) -> impl Iterator<Item = &Candle> {
        self.versions.values().filter_map(|v| v.records.last())
    }
    pub fn as_of(&self, available_at: i64) -> impl Iterator<Item = &Candle> {
        self.versions.values().filter_map(move |versions| {
            versions
                .records
                .iter()
                .rev()
                .find(|c| c.provenance.observed_at <= available_at)
        })
    }
}

/// Plan reads only from the caller's independently defined desired schedule; no
/// inference from the last timestamp. Old coverage of another revision/scope
/// cannot prove this job. `verify_from` requests a late-correction overlap.
pub fn recovery_ranges(
    desired: &HistoryRequest,
    previous: &[HistoryCoverage],
    verify_from: Option<i64>,
    interrupted_slot: Option<i64>,
) -> Vec<TimeRange> {
    let verified: BTreeSet<_> = previous
        .iter()
        .filter(|c| {
            c.series == *desired.series() && c.scope == *desired.scope() && c.pagination.is_some()
        })
        .flat_map(|c| {
            c.verified_slots
                .iter()
                .copied()
                .filter(|slot| c.requested.contains(*slot))
        })
        .collect();
    let mut reads: Vec<TimeRange> = Vec::new();
    for &slot in desired.slots() {
        if verified.contains(&slot)
            && !verify_from.is_some_and(|since| slot.end() > since)
            && interrupted_slot != Some(slot.start())
        {
            continue;
        }
        // Preserve holes and session breaks instead of treating them as data.
        if let Some(last) = reads.last_mut().filter(|last| last.end() == slot.start()) {
            *last = TimeRange::new(last.start(), slot.end()).expect("consecutive nonempty slots");
        } else {
            reads.push(slot);
        }
    }
    reads
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// Caller-generated fingerprint covers owner, namespace, plan, model, schema
    /// and seed policy. Calendar and adjustment are also in the series key.
    pub state_key: Label,
    pub series: SeriesId,
    pub route_epoch: u64,
    pub applied_through: i64,
}

pub fn checkpoint_before<'a>(
    checkpoints: &'a [Checkpoint],
    state_key: &Label,
    series: &SeriesId,
    route_epoch: u64,
    correction_start: i64,
) -> Option<&'a Checkpoint> {
    checkpoints
        .iter()
        .filter(|c| {
            &c.state_key == state_key
                && &c.series == series
                && c.route_epoch == route_epoch
                && c.applied_through < correction_start
        })
        .max_by_key(|c| c.applied_through)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferedCandle {
    pub candle: Candle,
    /// Partition delivery sequence, not the candle's native row revision.
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BarrierError {
    ScopeNotInBarrier,
    InvalidBarrier,
    ConflictingSequence,
    SequenceGap { scope: StreamScope, missing: u64 },
}

/// Positions are per connection/stream/epoch. No global cross-source cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarrierPosition {
    /// Last sequence already covered by the history candidate.
    pub covered_through: u64,
    /// Agreed subscription head; validates a missing tail as well as an internal gap.
    pub through: u64,
}

/// Only for streams with documented contiguous sequence semantics. Data newer
/// than `through` remains in the caller's durable live buffer for later use.
pub fn drain_barrier(
    barrier: &BTreeMap<StreamScope, BarrierPosition>,
    buffer: &[BufferedCandle],
) -> Result<Vec<BufferedCandle>, BarrierError> {
    if barrier.is_empty()
        || barrier
            .values()
            .any(|pos| pos.through < pos.covered_through)
    {
        return Err(BarrierError::InvalidBarrier);
    }
    let mut scopes = BTreeMap::<_, BTreeMap<_, &Candle>>::new();
    for event in buffer {
        let scope = &event.candle.provenance.scope;
        let pos = barrier.get(scope).ok_or(BarrierError::ScopeNotInBarrier)?;
        if event.sequence <= pos.covered_through || event.sequence > pos.through {
            continue;
        }
        match scopes.entry(scope).or_default().entry(event.sequence) {
            Entry::Vacant(slot) => {
                slot.insert(&event.candle);
            }
            Entry::Occupied(mut slot) => {
                let old = *slot.get();
                let new = &event.candle;
                if !old.same_delivery(new) || old.provenance.freshness != new.provenance.freshness {
                    return Err(BarrierError::ConflictingSequence);
                }
                if new.provenance.observed_at < old.provenance.observed_at {
                    slot.insert(new);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (scope, pos) in barrier {
        let mut seen = pos.covered_through;
        for (sequence, candle) in scopes.remove(scope).into_iter().flatten() {
            if seen.checked_add(1) != Some(sequence) {
                return Err(BarrierError::SequenceGap {
                    scope: scope.clone(),
                    missing: seen + 1,
                });
            }
            out.push(BufferedCandle {
                candle: candle.clone(),
                sequence,
            });
            seen = sequence;
        }
        if seen < pos.through {
            return Err(BarrierError::SequenceGap {
                scope: scope.clone(),
                missing: seen + 1,
            });
        }
    }
    Ok(out)
}

pub enum Handoff<'a> {
    /// The caller attests that the provider documents this sequence for the
    /// partition and tied `covered_through` to the exact backfill cut. Pass
    /// only deliveries for that series and scope; a filtered multiplexed stream
    /// without its own barrier cannot make this claim.
    DocumentedBarrier {
        scope: &'a StreamScope,
        position: BarrierPosition,
        buffer: &'a [BufferedCandle],
    },
    /// Apply a finalized resync after proving candle overlap. The caller
    /// retains any raw events; no event cursor is established.
    OverlapResync {
        current: &'a Backfill,
        range: TimeRange,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffQuality {
    /// The full provided partition cut was checked, not the later live tail.
    VerifiedBarrier(BarrierPosition),
    /// Finalized candles agree on this overlap; event completeness is unknown.
    OverlapOnly(Overlap),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffError {
    WrongPartition,
    UnverifiedBackfill,
    Barrier(BarrierError),
    Overlap(RouteError),
    Revision(RevisionError),
}

impl CandleLedger {
    /// Atomically merge a completed backfill and one bounded catch-up into
    /// this ledger. Only touched slots are staged, without copying their
    /// older revisions. The caller bounds and retains the live buffer and
    /// owns durable publication; this does not commit a `Backfill` cursor.
    pub fn handoff(
        &mut self,
        history: &Backfill,
        evidence: Handoff<'_>,
    ) -> Result<HandoffQuality, HandoffError> {
        self.check_backfill(history)?;
        let rows = history.candles().cloned();
        let (quality, staged) = match evidence {
            Handoff::DocumentedBarrier {
                scope,
                position,
                buffer,
            } => {
                if scope != &self.scope {
                    return Err(HandoffError::WrongPartition);
                }
                let contiguous =
                    drain_barrier(&BTreeMap::from([(scope.clone(), position)]), buffer)
                        .map_err(HandoffError::Barrier)?;
                (
                    HandoffQuality::VerifiedBarrier(position),
                    self.stage_rows(rows.chain(contiguous.into_iter().map(|event| event.candle))),
                )
            }
            Handoff::OverlapResync { current, range } => {
                self.check_backfill(current)?;
                let overlap =
                    compare_overlap(history, current, range).map_err(HandoffError::Overlap)?;
                (
                    HandoffQuality::OverlapOnly(overlap),
                    self.stage_rows(rows.chain(current.candles().cloned())),
                )
            }
        };
        for (at, versions) in staged.map_err(HandoffError::Revision)? {
            match self.versions.entry(at) {
                Entry::Vacant(entry) => {
                    entry.insert(versions);
                }
                Entry::Occupied(mut entry) => {
                    let old = entry.get_mut();
                    old.observed_through = versions.observed_through;
                    old.records.extend(versions.records.into_iter().skip(1));
                }
            }
        }
        Ok(quality)
    }

    fn check_backfill(&self, job: &Backfill) -> Result<(), HandoffError> {
        if job.request().series() != &self.series || job.request().scope() != &self.scope {
            return Err(HandoffError::WrongPartition);
        }
        if !job.coverage().complete() {
            return Err(HandoffError::UnverifiedBackfill);
        }
        Ok(())
    }

    fn stage_rows(
        &self,
        rows: impl IntoIterator<Item = Candle>,
    ) -> Result<BTreeMap<i64, Versions>, RevisionError> {
        let mut staged = Self::new(self.series.clone(), self.scope.clone());
        for row in rows {
            let at = row.slot.start();
            if let (Entry::Vacant(slot), Some(old)) =
                (staged.versions.entry(at), self.versions.get(&at))
            {
                slot.insert(Versions {
                    records: vec![old
                        .records
                        .last()
                        .expect("nonempty revision history")
                        .clone()],
                    observed_through: old.observed_through,
                });
            }
            staged.record(&self.series, row, RevisionPolicy::NativeOnly)?;
        }
        Ok(staged.versions)
    }
}
