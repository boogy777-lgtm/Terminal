//! External series resolution at the configuration boundary.
use crate::{graph::compile_internal, *};
use std::sync::atomic::{AtomicU64, Ordering};
use terminal_domain::identity::{PriceUnit, Resolution, SeriesId};

static NEXT_PLAN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn price_unit_matches(series: &SeriesId, ty: PortType) -> bool {
    match ty.unit {
        Unit::FixedPrice { currency, .. } => {
            matches!(&series.shape.price_unit, PriceUnit::Currency(actual) if actual.as_str().as_bytes() == currency)
        }
        _ => true,
    }
}

/// Caller-owned state namespace and instance, not a display name.
#[derive(Clone, Copy, Debug)]
pub struct BoundIdentity<'a> {
    pub namespace: &'a str,
    pub instance: &'a str,
}

/// One actual series and its declared port and time semantics.
#[derive(Clone, Copy, Debug)]
pub struct SeriesBinding<'a> {
    pub input: &'a str,
    pub series: &'a SeriesId,
    pub ty: PortType,
    /// Interval resolved from the series' versioned calendar rule by the
    /// caller's calendar service. Required for calendar resolutions and must
    /// be absent for fixed-second and event resolutions.
    pub calendar_interval: Option<Interval>,
    /// Stable, versioned identifier for the complete event-time policy.
    pub time_policy: &'a str,
}

/// An opaque dense input slot scoped to one particular compiled plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeriesHandle {
    pub(crate) token: u64,
    pub(crate) slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeriesValue {
    pub handle: SeriesHandle,
    pub value: Value,
}

/// Compile the actual graph with every external input resolved once.
///
/// Returned handles correspond to `bindings` order; for each trigger supply
/// values in the graph's input declaration order. Handles are deliberately
/// invalid in every other compiled plan, even an otherwise compatible plan.
/// The caller owns the returned handle vector, outside the plan's admission.
///
/// The caller must validate the series against its instrument catalog and
/// resolve opaque calendar rules to `calendar_interval` and all event-time
/// semantics to the supplied versioned policy identifier. A declared port is
/// checked against the graph, currency and resolved interval, but cannot prove
/// those external catalog or calendar assertions on its own.
pub fn compile_bound(
    registry: &Registry,
    spec: &GraphSpec<'_>,
    admission: Admission,
    owner: BoundIdentity<'_>,
    bindings: &[SeriesBinding<'_>],
) -> Result<(Plan, Vec<SeriesHandle>), CompileError> {
    use CompileErrorKind::*;
    if owner.namespace.is_empty() || owner.instance.is_empty() {
        return Err(CompileError::new("owner", InvalidDefinition("empty owner")));
    }
    if bindings.len() != spec.inputs.len() {
        return Err(CompileError::new("series", UnknownBinding));
    }
    let mut resolved = vec![None; spec.inputs.len()];
    for (index, binding) in bindings.iter().enumerate() {
        let slot = spec
            .inputs
            .iter()
            .position(|input| input.id == binding.input)
            .ok_or_else(|| CompileError::new(format!("series[{index}]"), UnknownBinding))?;
        if resolved[slot].replace(index).is_some() {
            return Err(CompileError::new(format!("series[{index}]"), DuplicateId));
        }
        if binding.ty != spec.inputs[slot].ty {
            return Err(CompileError::new(
                format!("series[{index}].type"),
                PortMismatch {
                    expected: spec.inputs[slot].ty,
                    actual: binding.ty,
                },
            ));
        }
        if !binding.series.is_explicit() || binding.time_policy.is_empty() {
            return Err(CompileError::new(
                format!("series[{index}]"),
                InvalidDefinition("incomplete series semantics"),
            ));
        }
        let shape = &binding.series.shape;
        if !price_unit_matches(binding.series, binding.ty) {
            return Err(CompileError::new(
                format!("series[{index}].type"),
                InvalidDefinition("series price currency"),
            ));
        }
        let resolution_matches = match (
            binding.ty.timeframe,
            &shape.resolution,
            binding.calendar_interval,
        ) {
            (Timeframe::Event, Resolution::Event, None) => true,
            (Timeframe::Bars { interval, .. }, Resolution::Calendar(_), Some(resolved)) => {
                interval == resolved
            }
            (
                Timeframe::Bars {
                    interval: Interval::Minutes(minutes),
                    ..
                },
                Resolution::Seconds(seconds),
                None,
            ) => minutes.checked_mul(60) == Some(seconds.get()),
            (
                Timeframe::Bars {
                    interval: Interval::Day,
                    ..
                },
                Resolution::Seconds(seconds),
                None,
            ) => seconds.get() == 86_400,
            (
                Timeframe::Bars {
                    interval: Interval::Week,
                    ..
                },
                Resolution::Seconds(seconds),
                None,
            ) => seconds.get() == 604_800,
            _ => false,
        };
        if !resolution_matches {
            return Err(CompileError::new(
                format!("series[{index}].type"),
                InvalidDefinition("series resolution"),
            ));
        }
    }
    let mut identity = Vec::new();
    fn text(output: &mut Vec<u8>, value: &str, limit: usize) -> Result<(), CompileError> {
        let len = output
            .len()
            .checked_add(8)
            .and_then(|n| n.checked_add(value.len()))
            .ok_or_else(crate::graph::size_overflow)?;
        if len > limit {
            return Err(CompileError::new(
                "budget",
                CompileErrorKind::Budget {
                    required: len,
                    limit,
                },
            ));
        }
        output
            .try_reserve(len - output.len())
            .map_err(|_| CompileError::new("budget", CompileErrorKind::Allocation))?;
        output.extend_from_slice(&(value.len() as u64).to_le_bytes());
        output.extend_from_slice(value.as_bytes());
        Ok(())
    }
    let limit = admission.remaining()?;
    text(&mut identity, "bound-series/v1", limit)?;
    text(&mut identity, owner.namespace, limit)?;
    text(&mut identity, owner.instance, limit)?;
    for binding in resolved
        .iter()
        .map(|index| &bindings[index.expect("complete bindings")])
    {
        text(&mut identity, &binding.series.key(), limit)?;
        text(&mut identity, binding.time_policy, limit)?;
    }
    let token = NEXT_PLAN
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| CompileError::new("series", SizeOverflow))?;
    let plan = compile_internal(registry, spec, admission, &identity, token)?;
    let mut handles = vec![SeriesHandle { token, slot: 0 }; bindings.len()];
    for (slot, index) in resolved.into_iter().enumerate() {
        handles[index.expect("complete bindings")].slot = slot;
    }
    Ok((plan, handles))
}

impl Plan {
    /// Evaluate only after every supplied handle has been checked.
    pub fn step_series(
        &mut self,
        context: StepContext,
        inputs: &[SeriesValue],
        available_events: usize,
    ) -> Result<Snapshot<'_>, StepError> {
        if context.journal_record.is_some() {
            return Err(StepError::ExplicitCauseNotAllowed);
        }
        self.step_bound(context, inputs, available_events)
    }
}
