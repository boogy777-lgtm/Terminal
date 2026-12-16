use crate::{
    declarative::{group, Group},
    Error,
};
use std::mem::size_of;
use terminal_graph::{
    Admission, BoundIdentity, GraphSpec, Mode, NodeId, Plan, Registry, SeriesBinding, SeriesHandle,
    SeriesValue, StepContext, StepError, TriggerId, TriggerKind, Value,
};

#[derive(PartialEq, Eq)]
struct Route {
    id: Box<str>,
    kind: TriggerKind,
    inputs: Box<[usize]>,
}

pub(super) struct Generation {
    pub(super) plan: Plan,
    pub(super) document: Box<[u8]>,
    pub(super) group: Option<Group>,
    pub(super) warmup_events: usize,
    routes: Box<[Route]>,
    handles: Vec<SeriesHandle>,
    scratch: Vec<SeriesValue>,
    allocated_bytes: usize,
}

fn add(total: usize, amount: usize) -> Result<usize, Error> {
    total
        .checked_add(amount)
        .ok_or(Error::Capacity("graph generation size overflow"))
}

fn array_bytes<T>(count: usize) -> Result<usize, Error> {
    count
        .checked_mul(size_of::<T>())
        .ok_or(Error::Capacity("graph generation size overflow"))
}

impl Generation {
    pub(super) fn output_dependencies<'a>(
        &self,
        bindings: &'a [SeriesBinding<'_>],
    ) -> Result<Vec<super::OutputDependencies<'a>>, Error> {
        let mut inputs = vec![None; bindings.len()];
        for (binding, &handle) in bindings.iter().zip(&self.handles) {
            let index = self
                .plan
                .bound_input_index(handle)
                .ok_or(Error::Invalid("compiled graph input layout"))?;
            let slot = inputs
                .get_mut(index)
                .ok_or(Error::Invalid("compiled graph input layout"))?;
            if slot.replace(binding.input).is_some() {
                return Err(Error::Invalid("compiled graph input layout"));
            }
        }
        self.plan
            .output_dependencies()
            .map_err(crate::computation)?
            .into_iter()
            .map(|output| {
                let inputs = output
                    .inputs
                    .into_iter()
                    .map(|index| {
                        inputs
                            .get(index)
                            .copied()
                            .flatten()
                            .ok_or(Error::Invalid("compiled graph input layout"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(super::OutputDependencies {
                    inputs,
                    warmup_events: output.warmup_events,
                })
            })
            .collect()
    }

    pub(super) fn compile(
        registry: &Registry,
        owner: BoundIdentity<'_>,
        bindings: &[SeriesBinding<'_>],
        capabilities: &[&str],
        document: &[u8],
        generation: Option<u64>,
        admission: Admission,
    ) -> Result<Self, Error> {
        group::with_spec(
            document,
            owner,
            registry,
            bindings,
            capabilities,
            |spec, mut group| {
                // Check before allocating anything proportional to caller bindings.
                if bindings.len() != spec.inputs.len() {
                    return Err(Error::Invalid("graph series binding count"));
                }
                if generation == Some(0) {
                    return Err(Error::Invalid("graph generation must be nonzero"));
                }
                let remaining = admission.remaining().map_err(crate::computation)?;
                let mut overhead = document.len();
                if let Some(group) = &group {
                    overhead = add(overhead, group.allocated_bytes())?;
                }
                overhead = add(overhead, array_bytes::<Route>(spec.triggers.len())?)?;
                overhead = add(overhead, array_bytes::<usize>(spec.inputs.len())?)?;
                overhead = add(overhead, array_bytes::<SeriesHandle>(bindings.len())?)?;
                overhead = add(overhead, array_bytes::<SeriesValue>(spec.inputs.len())?)?;
                for trigger in spec.triggers {
                    overhead = add(overhead, trigger.id.len())?;
                }
                let plan_budget = remaining
                    .checked_sub(overhead)
                    .ok_or(Error::Capacity("graph generation admission"))?
                    .min(super::super::PLAN_BYTES);
                let effective = GraphSpec {
                    generation: generation.unwrap_or(spec.generation),
                    ..*spec
                };
                let (plan, handles) = crate::graph_call(|| {
                    terminal_graph::compile_bound(
                        registry,
                        &effective,
                        Admission::new(plan_budget),
                        owner,
                        bindings,
                    )
                })?;
                // Plan nodes use the original dense specification indices.
                let warmup_events = if let Some(group) = &mut group {
                    group.set_compiled_warmups(&plan, spec.nodes.len())?
                } else {
                    let mut maximum = 0;
                    for index in 0..spec.nodes.len() {
                        let warmup = plan
                            .node_warmup(NodeId(index))
                            .ok_or(Error::Invalid("compiled graph node layout"))?;
                        maximum = maximum.max(warmup);
                    }
                    if plan.node_warmup(NodeId(spec.nodes.len())).is_some() {
                        return Err(Error::Invalid("compiled graph node layout"));
                    }
                    maximum
                };
                for index in 0..spec.triggers.len() {
                    if plan.required_event_capacity(TriggerId(index)) != Some(0) {
                        return Err(Error::Invalid("graph trigger may emit events"));
                    }
                }
                let routes = spec
                    .triggers
                    .iter()
                    .map(|trigger| {
                        let inputs = spec
                            .inputs
                            .iter()
                            .filter(|input| input.trigger == trigger.id)
                            .map(|input| {
                                bindings
                                    .iter()
                                    .position(|binding| binding.input == input.id)
                                    .ok_or(Error::Invalid("graph series binding"))
                            })
                            .collect::<Result<Vec<_>, _>>()?
                            .into_boxed_slice();
                        Ok(Route {
                            id: trigger.id.into(),
                            kind: trigger.kind,
                            inputs,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?
                    .into_boxed_slice();
                let scratch = Vec::with_capacity(spec.inputs.len());
                let document: Box<[u8]> = document.into();
                // compile_bound validates that each input belongs to exactly one
                // unique trigger, so the boxed route sizes equal the reservation.
                let mut allocated = add(plan.allocated_bytes(), overhead)?;
                allocated = add(
                    allocated,
                    array_bytes::<SeriesHandle>(
                        handles
                            .capacity()
                            .checked_sub(bindings.len())
                            .ok_or(Error::Capacity("graph series handle count"))?,
                    )?,
                )?;
                allocated = add(
                    allocated,
                    array_bytes::<SeriesValue>(
                        scratch
                            .capacity()
                            .checked_sub(spec.inputs.len())
                            .ok_or(Error::Capacity("graph scratch capacity"))?,
                    )?,
                )?;
                if allocated > remaining {
                    return Err(Error::Capacity("graph generation admission"));
                }
                Ok(Self {
                    plan,
                    document,
                    group,
                    warmup_events,
                    routes,
                    handles,
                    scratch,
                    allocated_bytes: allocated,
                })
            },
        )
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    /// The daily group promises a common usable history for all its members.
    /// A raw graph may instead request a deliberately partial replay.
    pub(super) fn check_history(&self, capacity: usize) -> Result<(), Error> {
        if self.group.is_some() && self.warmup_events > capacity {
            return Err(Error::Capacity("group warmup exceeds history capacity"));
        }
        Ok(())
    }

    pub(super) fn same_layout(&self, other: &Self) -> bool {
        self.routes == other.routes
    }

    pub(super) fn trigger_id(&self, name: &str) -> Option<TriggerId> {
        self.routes
            .iter()
            .position(|route| &*route.id == name)
            .map(TriggerId)
    }

    pub(super) fn step(
        &mut self,
        trigger: TriggerId,
        sequence: u64,
        time: i64,
        revision: u64,
        values: &[Value],
        mode: Mode,
    ) -> Result<(), Error> {
        let route = self
            .routes
            .get(trigger.0)
            .ok_or_else(|| crate::computation(StepError::UnknownTrigger(trigger)))?;
        if values.len() != route.inputs.len() {
            return Err(crate::computation(StepError::InputCount {
                expected: route.inputs.len(),
                actual: values.len(),
            }));
        }
        self.scratch.clear();
        self.scratch
            .extend(
                route
                    .inputs
                    .iter()
                    .zip(values)
                    .map(|(&binding, &value)| SeriesValue {
                        handle: self.handles[binding],
                        value,
                    }),
            );
        let context = StepContext {
            trigger,
            sequence,
            journal_record: None,
            time,
            revision,
            generation: self.plan.generation(),
            mode,
        };
        crate::graph_call(|| self.plan.step_series(context, &self.scratch, 0).map(|_| ()))
    }
}
