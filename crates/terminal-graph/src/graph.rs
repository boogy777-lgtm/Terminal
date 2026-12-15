use crate::{
    fingerprint::fingerprint,
    kernel::{ErasedKernel, Slot},
    *,
};
use std::{
    collections::{BTreeMap, VecDeque},
    mem::{size_of, swap},
    ops::Range,
};

struct Node {
    inputs: Range<usize>,
    outputs: Range<usize>,
    scratch_words: usize,
    max_events: usize,
    warmup_events: usize,
    execution: Execution,
}

enum Execution {
    Instant(Box<dyn ErasedKernel>),
    Delay { previous: Value },
}

struct Trigger {
    inputs: Range<usize>,
    schedule: Range<usize>,
    max_events: usize,
}

pub struct Plan {
    generation: u64,
    plan_hash: u64,
    nodes: Vec<Node>,
    bindings: Vec<usize>,
    triggers: Vec<Trigger>,
    trigger_inputs: Vec<usize>,
    schedule: Vec<NodeId>,
    slots: Vec<Slot>,
    slot_types: Vec<PortType>,
    exports: Vec<usize>,
    outputs: Vec<Value>,
    events: Vec<Event>,
    pending_events: Vec<Event>,
    scratch: Vec<u64>,
    last: Option<StepContext>,
    allocated_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot<'a> {
    pub context: Option<StepContext>,
    pub values: &'a [Value],
    pub events: &'a [Event],
}

impl Plan {
    pub fn plan_hash(&self) -> u64 {
        self.plan_hash
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Bounds for this generation's owned heap allocations; excludes OS/allocator metadata.
    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    pub fn node_warmup(&self, node: NodeId) -> Option<usize> {
        self.nodes.get(node.0).map(|node| node.warmup_events)
    }

    pub fn snapshot(&self) -> Snapshot<'_> {
        Snapshot {
            context: self.last,
            values: &self.outputs,
            events: &self.events,
        }
    }

    /// The caller supplies the currently available *reserved* capacity in
    /// its output sink. The configured upper bound is checked before work
    /// starts. On error there is no cursor advance: retain/replay the input.
    /// Inputs match the order of the trigger's inputs in the definition.
    pub fn step(
        &mut self,
        context: StepContext,
        inputs: &[Value],
        available_events: usize,
    ) -> Result<Snapshot<'_>, StepError> {
        if context.generation != self.generation {
            return Err(StepError::WrongGeneration {
                expected: self.generation,
                actual: context.generation,
            });
        }
        let previous = self.last.map(|last| last.sequence);
        if context.sequence == 0 || previous.is_some_and(|last| context.sequence <= last) {
            return Err(StepError::InvalidSequence {
                previous,
                incoming: context.sequence,
            });
        }
        let trigger = self
            .triggers
            .get(context.trigger.0)
            .ok_or(StepError::UnknownTrigger(context.trigger))?;
        let source_slots = &self.trigger_inputs[trigger.inputs.clone()];
        if inputs.len() != source_slots.len() {
            return Err(StepError::InputCount {
                expected: source_slots.len(),
                actual: inputs.len(),
            });
        }
        for (index, (&slot, &value)) in source_slots.iter().zip(inputs).enumerate() {
            let expected = self.slot_types[slot];
            if !expected.accepts(value) {
                return Err(StepError::InputType { index, expected });
            }
        }
        if available_events < trigger.max_events {
            return Err(StepError::Backpressure {
                available: available_events,
                required: trigger.max_events,
            });
        }

        let schedule = trigger.schedule.clone();
        let source_range = trigger.inputs.clone();
        self.pending_events.clear();
        for (&slot, &value) in source_slots.iter().zip(inputs) {
            self.slots[slot].staged = Some(value);
        }
        for index in schedule.clone() {
            let id = self.schedule[index];
            if let Err(fault) = self.stage_node(id, &context) {
                for &touched in &self.schedule[schedule.start..=index] {
                    let node = &mut self.nodes[touched.0];
                    if let Execution::Instant(kernel) = &mut node.execution {
                        kernel.abort();
                    }
                    for slot in &mut self.slots[node.outputs.clone()] {
                        slot.staged = None;
                    }
                }
                for &slot in &self.trigger_inputs[source_range] {
                    self.slots[slot].staged = None;
                }
                self.pending_events.clear();
                return Err(StepError::Kernel { node: id, fault });
            }
        }

        // Every fallible operation ended above. Delay capture sees the entire
        // staged step, including dependencies later in instantaneous order.
        for &id in &self.schedule[schedule.clone()] {
            let node = &mut self.nodes[id.0];
            match &mut node.execution {
                Execution::Instant(kernel) => kernel.commit(),
                Execution::Delay { previous } => {
                    *previous = self.slots[self.bindings[node.inputs.start]].read();
                }
            }
        }
        for &slot in &self.trigger_inputs[source_range] {
            publish(&mut self.slots[slot]);
        }
        for &id in &self.schedule[schedule] {
            for slot in &mut self.slots[self.nodes[id.0].outputs.clone()] {
                publish(slot);
            }
        }
        for (output, &slot) in self.outputs.iter_mut().zip(&self.exports) {
            *output = self.slots[slot].committed;
        }
        swap(&mut self.events, &mut self.pending_events);
        self.last = Some(context);
        Ok(self.snapshot())
    }

    fn stage_node(&mut self, id: NodeId, context: &StepContext) -> Result<(), KernelFault> {
        let node = &mut self.nodes[id.0];
        match &mut node.execution {
            Execution::Instant(kernel) => {
                let (prior, following) = self.slots.split_at_mut(node.outputs.start);
                let scratch = &mut self.scratch[..node.scratch_words];
                scratch.fill(0);
                let mut io = KernelIo {
                    node: id,
                    slots: prior,
                    inputs: &self.bindings[node.inputs.clone()],
                    outputs: &mut following[..node.outputs.len()],
                    output_types: &self.slot_types[node.outputs.clone()],
                    event_start: self.pending_events.len(),
                    events: &mut self.pending_events,
                    max_events: node.max_events,
                    scratch,
                    fault: None,
                };
                let kernel_result = kernel.stage(context, &mut io);
                // A plugin cannot suppress a bound violation by ignoring an
                // output/sink Result, or by returning a different error.
                if let Some(fault) = io.fault {
                    return Err(fault);
                }
                kernel_result?;
                io.finish()
            }
            Execution::Delay { previous } => {
                self.slots[node.outputs.start].staged = Some(*previous);
                Ok(())
            }
        }
    }
}

fn publish(slot: &mut Slot) {
    slot.committed = slot.staged.take().expect("completed slot");
}

#[derive(Clone, Copy)]
enum Resolved {
    Input(usize),
    Node { index: usize, port: usize },
}

impl Resolved {
    fn ty(self, spec: &GraphSpec<'_>, nodes: &[Definition<'_>]) -> PortType {
        match self {
            Self::Input(index) => spec.inputs[index].ty,
            Self::Node { index, port } => nodes[index].contract.outputs[port].ty,
        }
    }

    fn slot(self, bases: &[usize]) -> usize {
        match self {
            Self::Input(index) => index,
            Self::Node { index, port } => bases[index] + port,
        }
    }
}

struct Definition<'a> {
    factory: &'a dyn Factory,
    manifest: ModuleManifest,
    contract: NodeContract,
    clock: Option<usize>,
    sources: Vec<Resolved>,
}

/// Resolves exact implementation versions, validates and admits a candidate
/// without touching a running plan. The owner supplies concurrently retained
/// allocations in `admission`, replays into the candidate, then swaps plans.
pub fn compile(
    registry: &Registry,
    spec: &GraphSpec<'_>,
    admission: Admission,
) -> Result<Plan, CompileError> {
    use CompileErrorKind::*;
    admission.check(0)?;
    let triggers = index(spec.triggers.iter().map(|trigger| trigger.id), "triggers")?;
    let inputs = index(spec.inputs.iter().map(|input| input.id), "inputs")?;
    let nodes = index(spec.nodes.iter().map(|node| node.id), "nodes")?;
    let mut trigger_sources = vec![Vec::new(); spec.triggers.len()];
    let mut input_clocks = Vec::with_capacity(spec.inputs.len());
    for (index, input) in spec.inputs.iter().enumerate() {
        if !input.ty.valid() {
            return Err(CompileError::new(
                format!("inputs.{}.type", input.id),
                InvalidDefinition("port type"),
            ));
        }
        let &clock = triggers.get(input.trigger).ok_or_else(|| {
            CompileError::new(format!("inputs.{}.trigger", input.id), UnknownBinding)
        })?;
        trigger_sources[clock].push(index);
        input_clocks.push(clock);
    }

    let mut definitions = Vec::with_capacity(spec.nodes.len());
    for node in spec.nodes {
        let path = || format!("nodes.{}", node.id);
        let factory = registry
            .resolve(node.module)
            .map_err(|kind| CompileError::new(format!("{}.module", path()), kind))?;
        let manifest = factory.manifest();
        if manifest.module != node.module {
            return Err(CompileError::new(
                format!("{}.module", path()),
                InvalidDefinition("factory identity changed"),
            ));
        }
        if manifest.api_version != MODULE_API_VERSION {
            return Err(CompileError::new(
                format!("{}.module", path()),
                IncompatibleApi {
                    expected: MODULE_API_VERSION,
                    actual: manifest.api_version,
                },
            ));
        }
        for &capability in manifest.capabilities {
            if !spec.capabilities.contains(&capability) {
                return Err(CompileError::new(
                    format!("{}.module", path()),
                    MissingCapability(capability),
                ));
            }
        }
        let clock =
            node.trigger
                .map(|external| {
                    triggers.get(external).copied().ok_or_else(|| {
                        CompileError::new(format!("{}.trigger", path()), UnknownBinding)
                    })
                })
                .transpose()?;
        index(
            node.parameters.iter().map(|param| param.name),
            &format!("{}.parameters", path()),
        )?;
        let contract = factory.describe(node.parameters).map_err(|message| {
            CompileError::new(format!("{}.parameters", path()), InvalidParameter(message))
        })?;
        validate_contract(node, &contract, clock)?;
        definitions.push(Definition {
            factory,
            manifest,
            contract,
            clock,
            sources: Vec::new(),
        });
    }

    let resolve = |source, definitions: &[Definition<'_>]| match source {
        Source::Input(id) => inputs.get(id).copied().map(Resolved::Input),
        Source::Node { id, port } => {
            let &index = nodes.get(id)?;
            let port = definitions[index]
                .contract
                .outputs
                .iter()
                .position(|output| output.name == port)?;
            Some(Resolved::Node { index, port })
        }
    };
    for (index, node) in spec.nodes.iter().enumerate() {
        let contract = &definitions[index].contract;
        let mut sources = vec![None; contract.inputs.len()];
        for binding in node.bindings {
            let path = || format!("nodes.{}.bindings.{}", node.id, binding.port);
            let port = contract
                .inputs
                .iter()
                .position(|port| port.name == binding.port)
                .ok_or_else(|| CompileError::new(path(), UnknownBinding))?;
            if sources[port].is_some() {
                return Err(CompileError::new(path(), DuplicateId));
            }
            let source = resolve(binding.source, &definitions)
                .ok_or_else(|| CompileError::new(path(), UnknownBinding))?;
            let actual = source.ty(spec, &definitions);
            let expected = contract.inputs[port].ty;
            if actual != expected {
                return Err(CompileError::new(path(), PortMismatch { expected, actual }));
            }
            sources[port] = Some(source);
        }
        definitions[index].sources = sources
            .into_iter()
            .zip(&contract.inputs)
            .map(|(source, port)| {
                source.ok_or_else(|| {
                    CompileError::new(
                        format!("nodes.{}.bindings.{}", node.id, port.name),
                        UnknownBinding,
                    )
                })
            })
            .collect::<Result<_, _>>()?;
    }
    let exports = spec
        .outputs
        .iter()
        .enumerate()
        .map(|(index, source)| {
            resolve(*source, &definitions)
                .ok_or_else(|| CompileError::new(format!("outputs[{index}]"), UnknownBinding))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let order = topological_order(&definitions, spec)?;
    let mut bases = vec![0; definitions.len()];
    let mut slot_count = spec.inputs.len();
    let mut binding_count = 0;
    let mut kernel_bytes = 0;
    let mut scratch_words = 0;
    for &id in &order {
        let contract = &definitions[id].contract;
        bases[id] = slot_count;
        slot_count = add(slot_count, contract.outputs.len())?;
        binding_count = add(binding_count, contract.inputs.len())?;
        kernel_bytes = add(kernel_bytes, contract.storage_bytes)?;
        scratch_words = scratch_words.max(contract.scratch_words);
    }

    let mut memory = Memory(0);
    memory.add::<Trigger>(spec.triggers.len())?;
    memory.add::<usize>(spec.inputs.len())?;
    memory.add::<Node>(definitions.len())?;
    memory.add::<usize>(binding_count)?;
    memory.add::<Slot>(slot_count)?;
    memory.add::<PortType>(slot_count)?;
    memory.add::<usize>(exports.len())?;
    memory.add::<Value>(exports.len())?;
    memory.add::<u64>(scratch_words)?;
    admission.check(add(memory.0, kernel_bytes)?)?;

    // Measure schedules before creating their retained dense table. This
    // also avoids allocating an unbounded trigger-by-node matrix.
    let mut count = 0;
    let mut max_events = 0;
    let mut affected = vec![false; definitions.len()];
    for trigger in 0..spec.triggers.len() {
        let mut events = 0;
        for id in affected_nodes(trigger, &order, &definitions, &input_clocks, &mut affected) {
            count = add(count, 1)?;
            events = add(events, definitions[id.0].contract.max_events)?;
        }
        max_events = max_events.max(events);
    }
    memory.add::<NodeId>(count)?;
    memory.add::<Event>(max_events)?;
    memory.add::<Event>(max_events)?;
    admission.check(add(memory.0, kernel_bytes)?)?;

    let mut plan = Plan {
        generation: spec.generation,
        plan_hash: fingerprint(
            spec,
            definitions
                .iter()
                .map(|node| (&node.manifest, &node.contract)),
        ),
        nodes: reserve(definitions.len())?,
        bindings: reserve(binding_count)?,
        triggers: reserve(spec.triggers.len())?,
        trigger_inputs: reserve(spec.inputs.len())?,
        schedule: reserve(count)?,
        slots: reserve(slot_count)?,
        slot_types: reserve(slot_count)?,
        exports: reserve(exports.len())?,
        outputs: reserve(exports.len())?,
        events: reserve(max_events)?,
        pending_events: reserve(max_events)?,
        scratch: reserve(scratch_words)?,
        last: None,
        allocated_bytes: 0,
    };
    let plan_bytes = plan.storage_bytes()?;
    admission.check(add(plan_bytes, kernel_bytes)?)?;

    plan.slots.resize(
        slot_count,
        Slot {
            committed: Value::Missing,
            staged: None,
        },
    );
    plan.slot_types
        .extend(spec.inputs.iter().map(|input| input.ty));
    for &id in &order {
        plan.slot_types
            .extend(definitions[id].contract.outputs.iter().map(|port| port.ty));
    }
    plan.exports
        .extend(exports.into_iter().map(|source| source.slot(&bases)));
    plan.scratch.resize(scratch_words, 0);

    let mut actual_kernel_bytes = 0;
    for (index, node) in definitions.iter().enumerate() {
        let output_start = bases[index];
        let input_start = plan.bindings.len();
        plan.bindings
            .extend(node.sources.iter().map(|source| source.slot(&bases)));
        let execution = match node.contract.timing {
            Timing::Delay { initial } => {
                plan.slots[output_start].committed = initial;
                Execution::Delay { previous: initial }
            }
            Timing::Instant => {
                let prepared =
                    node.factory
                        .prepare(spec.nodes[index].parameters)
                        .map_err(|message| {
                            CompileError::new(
                                format!("nodes.{}.prepare", spec.nodes[index].id),
                                InvalidParameter(message),
                            )
                        })?;
                if prepared.bytes > node.contract.storage_bytes {
                    return Err(CompileError::new(
                        format!("nodes.{}.storage", spec.nodes[index].id),
                        FactoryStorage {
                            declared: node.contract.storage_bytes,
                            actual: prepared.bytes,
                        },
                    ));
                }
                actual_kernel_bytes = add(actual_kernel_bytes, prepared.bytes)?;
                Execution::Instant(prepared.runtime)
            }
        };
        plan.nodes.push(Node {
            inputs: input_start..plan.bindings.len(),
            outputs: output_start..output_start + node.contract.outputs.len(),
            scratch_words: node.contract.scratch_words,
            max_events: node.contract.max_events,
            warmup_events: node.contract.warmup_events,
            execution,
        });
    }
    for (trigger, sources) in trigger_sources.into_iter().enumerate() {
        let input_start = plan.trigger_inputs.len();
        let schedule_start = plan.schedule.len();
        let mut events = 0;
        plan.trigger_inputs.extend(sources);
        for id in affected_nodes(trigger, &order, &definitions, &input_clocks, &mut affected) {
            plan.schedule.push(id);
            events = add(events, definitions[id.0].contract.max_events)?;
        }
        plan.triggers.push(Trigger {
            inputs: input_start..plan.trigger_inputs.len(),
            schedule: schedule_start..plan.schedule.len(),
            max_events: events,
        });
    }
    plan.outputs
        .extend(plan.exports.iter().map(|&slot| plan.slots[slot].committed));
    plan.allocated_bytes = add(plan_bytes, actual_kernel_bytes)?;
    Ok(plan)
}

impl Plan {
    fn storage_bytes(&self) -> Result<usize, CompileError> {
        let mut size = Memory(0);
        size.vec(&self.nodes)?;
        size.vec(&self.bindings)?;
        size.vec(&self.triggers)?;
        size.vec(&self.trigger_inputs)?;
        size.vec(&self.schedule)?;
        size.vec(&self.slots)?;
        size.vec(&self.slot_types)?;
        size.vec(&self.exports)?;
        size.vec(&self.outputs)?;
        size.vec(&self.events)?;
        size.vec(&self.pending_events)?;
        size.vec(&self.scratch)?;
        Ok(size.0)
    }
}

fn validate_contract(
    node: &NodeSpec<'_>,
    contract: &NodeContract,
    clock: Option<usize>,
) -> Result<(), CompileError> {
    use CompileErrorKind::InvalidDefinition;
    for (name, ports) in [("inputs", &contract.inputs), ("outputs", &contract.outputs)] {
        let path = format!("nodes.{}.ports.{name}", node.id);
        index(ports.iter().map(|port| port.name), &path)?;
        if ports.iter().any(|port| !port.ty.valid()) {
            return Err(CompileError::new(path, InvalidDefinition("port type")));
        }
    }
    match contract.timing {
        Timing::Delay { initial } => {
            if clock.is_none()
                || contract.inputs.len() != 1
                || contract.outputs.len() != 1
                || contract.inputs[0].ty != contract.outputs[0].ty
                || initial == Value::Missing
                || !contract.outputs[0].ty.accepts(initial)
                || contract.max_events != 0
                || contract.storage_bytes != 0
                || contract.scratch_words != 0
                || contract.warmup_events != 0
            {
                return Err(CompileError::new(
                    format!("nodes.{}.delay", node.id),
                    InvalidDefinition(
                        "delay needs a clock, one matching port pair and a typed initial value",
                    ),
                ));
            }
        }
        Timing::Instant if clock.is_none() && contract.inputs.is_empty() => {
            return Err(CompileError::new(
                format!("nodes.{}.trigger", node.id),
                InvalidDefinition("node has no trigger"),
            ));
        }
        Timing::Instant => {}
    }
    Ok(())
}

fn affected_nodes<'a>(
    trigger: usize,
    order: &'a [usize],
    definitions: &'a [Definition<'_>],
    input_clocks: &'a [usize],
    affected: &'a mut [bool],
) -> impl Iterator<Item = NodeId> + 'a {
    affected.fill(false);
    order.iter().copied().filter_map(move |index| {
        let node = &definitions[index];
        let dirty = node.clock == Some(trigger)
            || (node.contract.timing == Timing::Instant
                && node.sources.iter().any(|source| match *source {
                    Resolved::Input(input) => input_clocks[input] == trigger,
                    Resolved::Node { index, .. } => affected[index],
                }));
        affected[index] = dirty;
        dirty.then_some(NodeId(index))
    })
}

fn topological_order(
    definitions: &[Definition<'_>],
    spec: &GraphSpec<'_>,
) -> Result<Vec<usize>, CompileError> {
    let mut outgoing = vec![Vec::new(); definitions.len()];
    let mut incoming = vec![0; definitions.len()];
    for (index, node) in definitions.iter().enumerate() {
        if node.contract.timing != Timing::Instant {
            continue;
        }
        for source in &node.sources {
            if let Resolved::Node {
                index: upstream, ..
            } = *source
            {
                outgoing[upstream].push(index);
                incoming[index] += 1;
            }
        }
    }
    let mut ready: VecDeque<_> = (0..definitions.len())
        .filter(|&node| incoming[node] == 0)
        .collect();
    let mut order = Vec::with_capacity(definitions.len());
    while let Some(node) = ready.pop_front() {
        order.push(node);
        for &dependent in &outgoing[node] {
            incoming[dependent] -= 1;
            if incoming[dependent] == 0 {
                ready.push_back(dependent);
            }
        }
    }
    if let Some(mut node) = incoming.iter().position(|&degree| degree != 0) {
        // Follow remaining upstream edges until a real cycle member repeats,
        // rather than blaming a downstream node that cannot be scheduled.
        let mut visited = vec![false; definitions.len()];
        while !visited[node] {
            visited[node] = true;
            node = definitions[node]
                .sources
                .iter()
                .find_map(|source| match *source {
                    Resolved::Node { index, .. } if incoming[index] != 0 => Some(index),
                    _ => None,
                })
                .expect("remaining edge");
        }
        return Err(CompileError::new(
            format!("nodes.{}.bindings", spec.nodes[node].id),
            CompileErrorKind::InstantCycle,
        ));
    }
    Ok(order)
}

fn index<'a>(
    ids: impl Iterator<Item = &'a str>,
    path: &str,
) -> Result<BTreeMap<&'a str, usize>, CompileError> {
    let mut index = BTreeMap::new();
    for (position, id) in ids.enumerate() {
        if id.is_empty() {
            return Err(CompileError::new(
                format!("{path}[{position}]"),
                CompileErrorKind::InvalidDefinition("empty ID"),
            ));
        }
        if index.insert(id, position).is_some() {
            return Err(CompileError::new(
                format!("{path}.{id}"),
                CompileErrorKind::DuplicateId,
            ));
        }
    }
    Ok(index)
}

pub(crate) fn add(a: usize, b: usize) -> Result<usize, CompileError> {
    a.checked_add(b).ok_or_else(size_overflow)
}

pub(crate) fn size_overflow() -> CompileError {
    CompileError::new("budget", CompileErrorKind::SizeOverflow)
}

pub(crate) fn reserve<T>(len: usize) -> Result<Vec<T>, CompileError> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| CompileError::new("budget", CompileErrorKind::Allocation))?;
    Ok(buffer)
}

struct Memory(usize);

impl Memory {
    fn add<T>(&mut self, len: usize) -> Result<(), CompileError> {
        self.0 = add(
            self.0,
            len.checked_mul(size_of::<T>()).ok_or_else(size_overflow)?,
        )?;
        Ok(())
    }

    fn vec<T>(&mut self, vector: &Vec<T>) -> Result<(), CompileError> {
        self.add::<T>(vector.capacity())
    }
}
