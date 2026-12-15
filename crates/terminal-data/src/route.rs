use crate::{coverage::Backfill, identity::*, provider::*};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub series: SeriesId,
    pub connection: Label,
}

impl Binding {
    pub fn provider<'a>(
        &self,
        registry: &'a ProviderRegistry,
    ) -> Option<&'a dyn MarketDataProvider> {
        let SeriesSource::Provider(provider) = &self.series.source else {
            return None;
        };
        registry.get(provider, &self.connection)
    }

    fn matches(&self, input: &Backfill) -> bool {
        &self.series == input.request().series()
            && self.connection == input.request().scope().connection
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Metadata,
    History,
    Current,
    Context,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataRoute {
    pub name: Label,
    pub composition: Versioned,
    pub metadata: Option<Binding>,
    pub history: Binding,
    pub current: Binding,
    pub context: Option<Binding>,
    pub require_realtime: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteError {
    IncompatibleShape,
    BindingMismatch,
    CoverageUnverified,
    NoOverlap,
    OverlapGap { at: i64 },
    SourceConflict { at: i64 },
    CorrectionRequired { at: i64 },
    CurrentUnavailable(InputStatus),
    RealtimeRequired,
    NoChange,
    EpochExhausted,
}

impl DataRoute {
    pub fn validate(&self) -> Result<(), RouteError> {
        if self.history.series.shape != self.current.series.shape
            || !self.history.series.shape.is_explicit()
        {
            return Err(RouteError::IncompatibleShape);
        }
        for binding in [&self.history, &self.current]
            .into_iter()
            .chain(self.metadata.iter())
            .chain(self.context.iter())
        {
            if !matches!(binding.series.source, SeriesSource::Provider(_)) {
                return Err(RouteError::BindingMismatch);
            }
        }
        if self.metadata.as_ref().is_some_and(|metadata| {
            metadata.series.shape.channel != Channel::Metadata
                || metadata.series.shape.instrument != self.history.series.shape.instrument
        }) {
            return Err(RouteError::BindingMismatch);
        }
        Ok(())
    }
    pub fn binding(&self, role: Role) -> Option<&Binding> {
        match role {
            Role::Metadata => self.metadata.as_ref(),
            Role::History => Some(&self.history),
            Role::Current => Some(&self.current),
            Role::Context => self.context.as_ref(),
        }
    }
    pub fn output_series(&self) -> SeriesId {
        SeriesId {
            shape: self.history.series.shape.clone(),
            source: SeriesSource::Composite(self.composition.clone()),
        }
    }
    pub fn check_current(&self, cap: &CapabilitySnapshot) -> Result<(), RouteError> {
        if cap.series != self.current.series || cap.connection != self.current.connection {
            return Err(RouteError::BindingMismatch);
        }
        let mut access = InputStatus::Unsupported;
        let mut permitted = false;
        for current in cap
            .capabilities
            .iter()
            .filter(|c| matches!(c.operation, Operation::Push | Operation::Poll))
        {
            match current.entitlement {
                Entitlement::Granted => {
                    if !self.require_realtime || current.freshness == Freshness::Realtime {
                        return Ok(());
                    }
                    permitted = true;
                }
                Entitlement::Denied if access != InputStatus::AuthRequired => {
                    access = InputStatus::NotEntitled;
                }
                Entitlement::AuthRequired => access = InputStatus::AuthRequired,
                Entitlement::Unknown if access == InputStatus::Unsupported => {
                    access = InputStatus::AccessUnknown;
                }
                _ => {}
            }
        }
        if permitted {
            Err(RouteError::RealtimeRequired)
        } else {
            Err(RouteError::CurrentUnavailable(access))
        }
    }
    pub fn verify_handoff(
        &self,
        history: &Backfill,
        current: &Backfill,
        overlap: TimeRange,
    ) -> Result<Overlap, RouteError> {
        self.validate()?;
        if !self.history.matches(history) || !self.current.matches(current) {
            return Err(RouteError::BindingMismatch);
        }
        compare_overlap(history, current, overlap)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overlap {
    pub range: TimeRange,
    pub bars: usize,
    /// Matching bars prove the overlap only; without a documented sequence
    /// barrier there is no assertion of continuous event-level coverage.
    pub event_barrier_verified: bool,
}

/// Exact finalized OHLCV equality on every expected slot. Equal source
/// revision numbers are neither required nor sufficient across providers.
pub fn compare_overlap(
    old: &Backfill,
    new: &Backfill,
    range: TimeRange,
) -> Result<Overlap, RouteError> {
    let a = old.request();
    let b = new.request();
    if a.series().shape != b.series().shape {
        return Err(RouteError::IncompatibleShape);
    }
    if !a.range().contains(range) || !b.range().contains(range) {
        return Err(RouteError::NoOverlap);
    }
    let touches = |slot: &TimeRange| slot.start() < range.end() && range.start() < slot.end();
    let mut left = a.slots().iter().filter(|s| touches(s));
    let mut right = b.slots().iter().filter(|s| touches(s));
    let mut bars_a = old.candles().filter(|bar| touches(&bar.slot));
    let mut bars_b = new.candles().filter(|bar| touches(&bar.slot));
    let mut bars = 0;
    loop {
        match (left.next(), right.next()) {
            (None, None) => break,
            (Some(a), Some(b)) if a == b && range.contains(*a) => {
                let at = a.start();
                let l = bars_a
                    .next()
                    .filter(|bar| bar.slot == *a && bar.finality == Finality::Final);
                let r = bars_b
                    .next()
                    .filter(|bar| bar.slot == *a && bar.finality == Finality::Final);
                let (Some(l), Some(r)) = (l, r) else {
                    return Err(RouteError::OverlapGap { at });
                };
                if l.values != r.values {
                    if old.request().series() == new.request().series()
                        && l.provenance.scope == r.provenance.scope
                        && l.provenance.native_id == r.provenance.native_id
                        && match (l.provenance.native_revision, r.provenance.native_revision) {
                            (Some(before), Some(after)) => after > before,
                            (None, None) => r.provenance.observed_at > l.provenance.observed_at,
                            _ => false,
                        }
                    {
                        return Err(RouteError::CorrectionRequired { at });
                    }
                    return Err(RouteError::SourceConflict { at });
                }
                bars += 1;
            }
            (a, b) => {
                return Err(RouteError::OverlapGap {
                    at: a
                        .into_iter()
                        .chain(b)
                        .map(|s| s.start())
                        .min()
                        .expect("at least one slot"),
                })
            }
        }
    }
    if bars == 0 {
        return Err(RouteError::NoOverlap);
    }
    if old.coverage().pagination.is_none() || new.coverage().pagination.is_none() {
        return Err(RouteError::CoverageUnverified);
    }
    Ok(Overlap {
        range,
        bars,
        event_barrier_verified: false,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub epoch: u64,
    pub role: Role,
    pub from: Binding,
    pub to: Binding,
    pub reason: Label,
    pub changed_at: i64,
    pub overlap: Overlap,
    /// The caller must validate/reseed dependent models before publishing.
    pub requires_rewarm: bool,
}

#[derive(Debug, Clone)]
pub struct RoutedSeries {
    route: DataRoute,
    epoch: u64,
    lineage: Vec<Transition>,
}

impl RoutedSeries {
    pub fn activate(
        route: DataRoute,
        current: &CapabilitySnapshot,
        history: &Backfill,
        live: &Backfill,
        overlap: TimeRange,
    ) -> Result<Self, RouteError> {
        route.check_current(current)?;
        route.verify_handoff(history, live, overlap)?;
        Ok(Self {
            route,
            epoch: 0,
            lineage: Vec::new(),
        })
    }
    pub fn route(&self) -> &DataRoute {
        &self.route
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn lineage(&self) -> &[Transition] {
        &self.lineage
    }

    /// Explicit source change only. A failed proof never changes the active binding.
    pub fn replace_current(
        &mut self,
        candidate: Binding,
        change: CurrentReplacement<'_>,
    ) -> Result<&Transition, RouteError> {
        if candidate == self.route.current {
            return Err(RouteError::NoChange);
        }
        if !self.route.current.matches(change.previous) || !candidate.matches(change.replacement) {
            return Err(RouteError::BindingMismatch);
        }
        let mut next = self.route.clone();
        let from = std::mem::replace(&mut next.current, candidate.clone());
        next.validate()?;
        next.check_current(change.capability)?;
        let overlap = compare_overlap(change.previous, change.replacement, change.overlap)?;
        let epoch = self
            .epoch
            .checked_add(1)
            .ok_or(RouteError::EpochExhausted)?;
        self.lineage.push(Transition {
            epoch,
            role: Role::Current,
            from,
            to: candidate,
            reason: change.reason,
            changed_at: change.changed_at,
            overlap,
            requires_rewarm: true,
        });
        self.epoch = epoch;
        self.route = next;
        Ok(self.lineage.last().expect("just pushed"))
    }
}

pub struct CurrentReplacement<'a> {
    pub capability: &'a CapabilitySnapshot,
    pub previous: &'a Backfill,
    pub replacement: &'a Backfill,
    pub overlap: TimeRange,
    pub reason: Label,
    pub changed_at: i64,
}
