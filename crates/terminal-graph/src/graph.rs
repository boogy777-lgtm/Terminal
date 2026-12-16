use crate::{
    fingerprint::fingerprint,
    kernel::{ErasedKernel, Slot},
    *,
};
use std::{
    any::Any,
    collections::{BTreeMap, VecDeque},
    mem::{size_of, swap},
    ops::Range,
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
};

#[derive(Clone, Copy, Default)]
struct FaultState {
    own: Option<(StepContext, NodeFault)>,
    cause: Option<NodeId>,
}

enum StageFailure {
    Kernel(KernelFault),
    Unwind(Box<dyn Any + Send>),
}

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
    projection: Projection,
    max_events: usize,
}

enum Projection {
    All,
    Selected(Range<usize>),
}

pub struct Plan {
    generation: u64,
    plan_hash: u64,
    identity: Vec<u8>,
    bound_token: u64,
    bound_values: Vec<Value>,
    seed: RunSeed,
    seed_locked: bool,
    nodes: Vec<Node>,
    bindings: Vec<usize>,
    triggers: Vec<Trigger>,
    trigger_inputs: Vec<usize>,
    schedule: Vec<NodeId>,
    slots: Vec<Slot>,
    slot_types: Vec<PortType>,
    exports: Vec<usize>,
    selected_exports: Vec<usize>,
    outputs: Vec<Value>,
    events: Vec<Event>,
    pending_events: Vec<Event>,
    scratch: Vec<u64>,
    faults: Vec<FaultState>,
    has_faults: bool,
    last: Option<StepContext>,
    last_work: Option<StepWork>,
    allocated_bytes: usize,
}

/// Work committed by a single graph step, excluding caller reads and kernel internals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepWork {
    pub inputs: usize,
    pub nodes: usize,
    /// Full passes over the exported snapshot, independent of the trigger.
    pub output_scans: usize,
    /// Value copies to exported positions, including repeated aliases.
    pub output_writes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot<'a> {
    pub context: Option<StepContext>,
    pub values: &'a [Value],
    pub events: &'a [Event],
}

/// Cold-query prerequisites for one exported slot. Input indices refer to
/// the graph's input declaration order, not the caller's binding order.
#[derive(Debug, PartialEq, Eq)]
pub struct OutputDependencies {
    pub inputs: Vec<usize>,
    pub warmup_events: usize,
}

impl Snapshot<'_> {
    /// Identity of the committed evaluation, or `None` before the first step.
    pub fn evaluation_id(&self) -> Option<EvaluationId> {
        self.context.map(StepContext::evaluation_id)
    }
}

#[derive(Debug)]
struct CheckpointNode {
    bytes: Range<usize>,
    delay: Option<Value>,
}

/// An owned, bounded in-process checkpoint. Kernel bytes are module-defined;
/// identity and structural metadata are kept private and checked on restore.
#[derive(Debug)]
pub struct Checkpoint {
    generation: u64,
    identity: Vec<u8>,
    seed: RunSeed,
    nodes: Vec<CheckpointNode>,
    bytes: Vec<u8>,
    slots: Vec<Value>,
    events: Vec<Event>,
    last: Option<StepContext>,
    allocated_bytes: usize,
}

impl Checkpoint {
    /// Includes this value and the capacities of all its owned vectors,
    /// excluding allocator metadata.
    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    /// Access a kernel's fixed-size payload for module-specific inspection or
    /// editing. Restore always validates it again.
    /// Structural metadata and byte lengths cannot be changed through this API.
    pub fn node_state_mut(&mut self, node: NodeId) -> Option<&mut [u8]> {
        let entry = self.nodes.get(node.0)?;
        if entry.delay.is_some() {
            return None;
        }
        Some(&mut self.bytes[entry.bytes.clone()])
    }
}

impl Plan {
    /// Diagnostics are not durable state. Failed steps preserve the last receipt.
    pub fn last_work(&self) -> Option<StepWork> {
        self.last_work
    }

    /// Stable diagnostic fingerprint of the definition, not a collision-safe
    /// identity or a key authorizing reuse of state across node instances.
    pub fn plan_hash(&self) -> u64 {
        self.plan_hash
    }

    /// Canonical compiled definition, including bound identity when present.
    /// Generation and run seed are separate; `plan_hash` is diagnostic only.
    pub fn canonical_identity(&self) -> &[u8] {
        &self.identity
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn run_seed(&self) -> RunSeed {
        self.seed
    }

    /// Exact state/warmup compatibility, not a diagnostic hash comparison.
    /// Returns false for legacy positional plans with unknown actual bindings.
    pub fn state_compatible(&self, other: &Self) -> bool {
        self.bound_token != 0
            && other.bound_token != 0
            && self.generation == other.generation
            && self.identity == other.identity
            && self.seed == other.seed
    }

    /// Seed is set once before the first successful step or restore.
    pub fn set_run_seed(&mut self, seed: RunSeed) -> Result<(), SeedError> {
        if seed.version != 1 {
            return Err(SeedError::UnsupportedVersion(seed.version));
        }
        if self.seed_locked {
            return Err(SeedError::AlreadyStarted);
        }
        self.seed = seed;
        Ok(())
    }

    /// Bounds for this generation's owned heap allocations; excludes OS/allocator metadata.
    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    pub fn node_warmup(&self, node: NodeId) -> Option<usize> {
        self.nodes.get(node.0).map(|node| node.warmup_events)
    }

    /// Resolve a handle only in the bound plan that produced it.
    pub fn bound_input_index(&self, handle: SeriesHandle) -> Option<usize> {
        (self.bound_token != 0
            && handle.token == self.bound_token
            && handle.slot < self.trigger_inputs.len())
        .then_some(handle.slot)
    }

    /// Traverse actual compiled slot bindings, in snapshot export order.
    /// The warmup is the maximum declared local minimum among reachable nodes;
    /// it is not a guarantee that a computed value is present.
    pub fn output_dependencies(&self) -> Result<Vec<OutputDependencies>, CompileError> {
        let input_count = self.trigger_inputs.len();
        let mut producers = reserve(self.slots.len())?;
        producers.resize(self.slots.len(), None);
        for (index, node) in self.nodes.iter().enumerate() {
            for slot in node.outputs.clone() {
                producers[slot] = Some(index);
            }
        }
        let mut seen_slots = reserve(self.slots.len())?;
        seen_slots.resize(self.slots.len(), false);
        let mut seen_nodes = reserve(self.nodes.len())?;
        seen_nodes.resize(self.nodes.len(), false);
        let mut pending = reserve(self.slots.len())?;
        let mut result = reserve(self.exports.len())?;
        for &export in &self.exports {
            seen_slots.fill(false);
            seen_nodes.fill(false);
            pending.clear();
            seen_slots[export] = true;
            pending.push(export);
            let mut warmup_events = 0;
            while let Some(slot) = pending.pop() {
                if let Some(index) = producers[slot] {
                    if seen_nodes[index] {
                        continue;
                    }
                    seen_nodes[index] = true;
                    let node = &self.nodes[index];
                    warmup_events = warmup_events.max(node.warmup_events);
                    for &source in &self.bindings[node.inputs.clone()] {
                        if !seen_slots[source] {
                            seen_slots[source] = true;
                            pending.push(source);
                        }
                    }
                }
            }
            let used = &seen_slots[..input_count];
            let mut inputs = reserve(used.iter().filter(|&&seen| seen).count())?;
            inputs.extend(
                used.iter()
                    .enumerate()
                    .filter_map(|(index, &seen)| seen.then_some(index)),
            );
            result.push(OutputDependencies {
                inputs,
                warmup_events,
            });
        }
        Ok(result)
    }

    /// Last outstanding direct failure or one of its transitive dependants.
    /// Returns `None` for an invalid handle. Diagnostics are bounded by node
    /// count, are not checkpointed, and clear after a successful step that
    /// executes the failed node, or after a successful restore. When several
    /// failures reach a node, one cause is reported; direct failures take priority.
    pub fn node_diagnostic(&self, node: NodeId) -> Option<NodeDiagnostic> {
        let state = self.faults.get(node.0)?;
        let Some(cause) = state.cause else {
            return Some(NodeDiagnostic::Healthy);
        };
        let (context, fault) = self.faults[cause.0].own.expect("diagnostic root");
        Some(if cause == node {
            NodeDiagnostic::Failed { context, fault }
        } else {
            NodeDiagnostic::Dependent {
                node: cause,
                context,
                fault,
            }
        })
    }

    /// Maximum number of events this trigger can produce in one step.
    ///
    /// A caller can reserve this much sink capacity before invoking `step`.
    /// The bound is the sum of the declared limits of its affected nodes;
    /// `None` means the handle's index is outside this plan. As with all
    /// trigger handles, the caller must use it with its compiled generation.
    pub fn required_event_capacity(&self, trigger: TriggerId) -> Option<usize> {
        self.triggers
            .get(trigger.0)
            .map(|trigger| trigger.max_events)
    }

    pub fn snapshot(&self) -> Snapshot<'_> {
        Snapshot {
            context: self.last,
            values: &self.outputs,
            events: &self.events,
        }
    }

    /// Capture all committed state within a caller-supplied byte budget.
    /// Unsupported kernels are rejected; replay is never silently substituted.
    pub fn checkpoint(&self, limit: usize) -> Result<Checkpoint, CheckpointError> {
        let mut byte_count = 0usize;
        for (index, node) in self.nodes.iter().enumerate() {
            if let Execution::Instant(kernel) = &node.execution {
                let count = kernel
                    .checkpoint_size()
                    .ok_or(CheckpointError::Unsupported {
                        node: NodeId(index),
                    })?;
                byte_count = byte_count
                    .checked_add(count)
                    .ok_or(CheckpointError::SizeOverflow)?;
            }
        }
        let mut required = size_of::<Checkpoint>();
        for (count, item_size) in [
            (self.identity.len(), size_of::<u8>()),
            (self.nodes.len(), size_of::<CheckpointNode>()),
            (byte_count, size_of::<u8>()),
            (self.slots.len(), size_of::<Value>()),
            (self.events.len(), size_of::<Event>()),
        ] {
            required = required
                .checked_add(
                    count
                        .checked_mul(item_size)
                        .ok_or(CheckpointError::SizeOverflow)?,
                )
                .ok_or(CheckpointError::SizeOverflow)?;
        }
        if required > limit {
            return Err(CheckpointError::Budget { required, limit });
        }

        let mut checkpoint = Checkpoint {
            generation: self.generation,
            identity: checkpoint_vec(self.identity.len())?,
            seed: self.seed,
            nodes: checkpoint_vec(self.nodes.len())?,
            bytes: checkpoint_vec(byte_count)?,
            slots: checkpoint_vec(self.slots.len())?,
            events: checkpoint_vec(self.events.len())?,
            last: self.last,
            allocated_bytes: 0,
        };
        let mut actual = size_of::<Checkpoint>();
        for (count, item_size) in [
            (checkpoint.identity.capacity(), size_of::<u8>()),
            (checkpoint.nodes.capacity(), size_of::<CheckpointNode>()),
            (checkpoint.bytes.capacity(), size_of::<u8>()),
            (checkpoint.slots.capacity(), size_of::<Value>()),
            (checkpoint.events.capacity(), size_of::<Event>()),
        ] {
            actual = actual
                .checked_add(
                    count
                        .checked_mul(item_size)
                        .ok_or(CheckpointError::SizeOverflow)?,
                )
                .ok_or(CheckpointError::SizeOverflow)?;
        }
        if actual > limit {
            return Err(CheckpointError::Budget {
                required: actual,
                limit,
            });
        }
        checkpoint.allocated_bytes = actual;
        checkpoint.identity.extend_from_slice(&self.identity);
        checkpoint.bytes.resize(byte_count, 0);
        checkpoint
            .slots
            .extend(self.slots.iter().map(|slot| slot.committed));
        checkpoint.events.extend_from_slice(&self.events);
        let mut offset = 0;
        for (index, node) in self.nodes.iter().enumerate() {
            match &node.execution {
                Execution::Delay { previous } => checkpoint.nodes.push(CheckpointNode {
                    bytes: offset..offset,
                    delay: Some(*previous),
                }),
                Execution::Instant(kernel) => {
                    // The declared fixed size must remain stable.
                    let size = kernel
                        .checkpoint_size()
                        .ok_or(CheckpointError::Unsupported {
                            node: NodeId(index),
                        })?;
                    let end = offset
                        .checked_add(size)
                        .ok_or(CheckpointError::SizeOverflow)?;
                    if end > byte_count {
                        return Err(CheckpointError::Incompatible);
                    }
                    kernel
                        .write_checkpoint(&mut checkpoint.bytes[offset..end])
                        .map_err(|fault| CheckpointError::Kernel {
                            node: NodeId(index),
                            fault,
                        })?;
                    checkpoint.nodes.push(CheckpointNode {
                        bytes: offset..end,
                        delay: None,
                    });
                    offset = end;
                }
            }
        }
        if offset != byte_count {
            return Err(CheckpointError::Incompatible);
        }
        Ok(checkpoint)
    }

    /// Validate every payload and all plan identity fields before changing any
    /// node, slot, event or cursor. Kernel restore is an infallible contract.
    ///
    /// This restores the captured cursor as well as state, including when it
    /// rewinds a plan. The owner must coordinate checkpoint selection with
    /// external effects: restoring an older checkpoint cannot retract effects
    /// already dispatched, nor prevent their redelivery.
    pub fn restore(&mut self, checkpoint: &Checkpoint) -> Result<(), CheckpointError> {
        if checkpoint.generation != self.generation
            || checkpoint.identity != self.identity
            || checkpoint.seed != self.seed
            || checkpoint.nodes.len() != self.nodes.len()
            || checkpoint.slots.len() != self.slots.len()
            || checkpoint.events.len() > self.events.capacity()
        {
            return Err(CheckpointError::Incompatible);
        }
        for (index, (node, saved)) in self.nodes.iter().zip(&checkpoint.nodes).enumerate() {
            match (&node.execution, saved.delay) {
                (Execution::Delay { .. }, Some(_)) if saved.bytes.is_empty() => {}
                (Execution::Instant(kernel), None) => {
                    let size = kernel
                        .checkpoint_size()
                        .ok_or(CheckpointError::Unsupported {
                            node: NodeId(index),
                        })?;
                    if saved.bytes.len() != size || saved.bytes.end > checkpoint.bytes.len() {
                        return Err(CheckpointError::Incompatible);
                    }
                    kernel
                        .validate_checkpoint(&checkpoint.bytes[saved.bytes.clone()])
                        .map_err(|fault| CheckpointError::Kernel {
                            node: NodeId(index),
                            fault,
                        })?;
                }
                _ => return Err(CheckpointError::Incompatible),
            }
        }
        for (node, saved) in self.nodes.iter_mut().zip(&checkpoint.nodes) {
            match &mut node.execution {
                Execution::Delay { previous } => *previous = saved.delay.expect("validated delay"),
                Execution::Instant(kernel) => {
                    kernel.restore_checkpoint(&checkpoint.bytes[saved.bytes.clone()]);
                }
            }
        }
        for (slot, &value) in self.slots.iter_mut().zip(&checkpoint.slots) {
            slot.committed = value;
            slot.staged = None;
        }
        project_all(&self.exports, &self.slots, &mut self.outputs);
        self.events.clear();
        self.events.extend_from_slice(&checkpoint.events);
        self.pending_events.clear();
        self.last = checkpoint.last;
        self.last_work = None;
        self.seed_locked = true;
        if self.has_faults {
            self.faults.fill(FaultState::default());
            self.has_faults = false;
        }
        Ok(())
    }

    /// The caller supplies the currently available *reserved* capacity in
    /// its output sink. The configured upper bound is checked before work
    /// starts. On error there is no cursor advance: retain/replay the input.
    /// Inputs match the order of the trigger's inputs in the definition.
    ///
    /// The `(generation, sequence)` evaluation ID is shared by all nodes.
    /// Successful sequences strictly increase, so even a changed trigger,
    /// context or input cannot cause a second commit at an accepted sequence.
    /// Only the cursor is retained; rejected attempts are not bound to their
    /// inputs and may be corrected before retry. The caller must not dispatch
    /// graph edges again through an independent event bus.
    ///
    /// Atomicity covers plan state, values and emitted events, not external
    /// delivery. A snapshot can be read repeatedly; it is not a delivery
    /// acknowledgement. Checkpoint and sink/outbox must be coordinated by the
    /// owner if effects must survive crashes exactly once.
    ///
    /// With unwinding enabled, a panic from trusted kernel staging is cleaned
    /// up, recorded as a diagnostic and resumed to the caller. This relies on
    /// the kernel staging contract; it does not isolate a panic in commit, an
    /// abort, native faults, or mutation through interior mutability.
    pub fn step(
        &mut self,
        context: StepContext,
        inputs: &[Value],
        available_events: usize,
    ) -> Result<Snapshot<'_>, StepError> {
        if context.journal_record.is_some() {
            return Err(StepError::ExplicitCauseNotAllowed);
        }
        self.step_positional(context, inputs, available_events)
    }

    pub(crate) fn step_positional(
        &mut self,
        context: StepContext,
        inputs: &[Value],
        available_events: usize,
    ) -> Result<Snapshot<'_>, StepError> {
        if self.bound_token != 0 {
            return Err(StepError::BoundInputsRequired);
        }
        self.step_inner(context, inputs, available_events)
    }

    pub(crate) fn step_bound(
        &mut self,
        context: StepContext,
        inputs: &[crate::series::SeriesValue],
        available_events: usize,
    ) -> Result<Snapshot<'_>, StepError> {
        if self.bound_token == 0 {
            return Err(StepError::BoundInputsRequired);
        }
        let trigger = self
            .triggers
            .get(context.trigger.0)
            .ok_or(StepError::UnknownTrigger(context.trigger))?;
        let slots = &self.trigger_inputs[trigger.inputs.clone()];
        if slots.len() != inputs.len() {
            return Err(StepError::InputCount {
                expected: slots.len(),
                actual: inputs.len(),
            });
        }
        for (index, (&slot, input)) in slots.iter().zip(inputs).enumerate() {
            if input.handle.token != self.bound_token || input.handle.slot != slot {
                return Err(StepError::InvalidSeriesHandle { index });
            }
        }
        let mut values = std::mem::take(&mut self.bound_values);
        values.clear();
        values.extend(inputs.iter().map(|input| input.value));
        let result = catch_unwind(AssertUnwindSafe(|| {
            self.step_inner(context, &values, available_events)
                .map(|_| ())
        }));
        self.bound_values = values;
        match result {
            Ok(result) => result?,
            Err(payload) => resume_unwind(payload),
        }
        Ok(self.snapshot())
    }

    /// Validate the positional input shape in trigger order, including for bound
    /// plans, without mutating the plan or executing kernels.
    ///
    /// This checks the generation, positive monotonic sequence, trigger, input
    /// count and types, and event budget. It does not grant permission to step
    /// or establish the validity of any series handle or journal cause.
    pub fn validate_inputs(
        &self,
        context: StepContext,
        inputs: &[Value],
        available_events: usize,
    ) -> Result<(), StepError> {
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
        Ok(())
    }

    fn step_inner(
        &mut self,
        context: StepContext,
        inputs: &[Value],
        available_events: usize,
    ) -> Result<Snapshot<'_>, StepError> {
        self.validate_inputs(context, inputs, available_events)?;
        let trigger = &self.triggers[context.trigger.0];
        let source_slots = &self.trigger_inputs[trigger.inputs.clone()];

        let schedule = trigger.schedule.clone();
        let source_range = trigger.inputs.clone();
        let mut work = StepWork {
            inputs: source_range.len(),
            nodes: schedule.len(),
            ..StepWork::default()
        };
        self.pending_events.clear();
        for (&slot, &value) in source_slots.iter().zip(inputs) {
            self.slots[slot].staged = Some(value);
        }
        for index in schedule.clone() {
            let id = self.schedule[index];
            if let Err(failure) = self.stage_node(id, &context) {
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
                let diagnostic = match &failure {
                    StageFailure::Kernel(fault) => NodeFault::Kernel(*fault),
                    StageFailure::Unwind(_) => NodeFault::Unwind,
                };
                self.faults[id.0].own = Some((context, diagnostic));
                self.has_faults = true;
                self.recompute_diagnostics();
                match failure {
                    StageFailure::Kernel(fault) => {
                        return Err(StepError::Kernel { node: id, fault })
                    }
                    StageFailure::Unwind(payload) => resume_unwind(payload),
                }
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
        for &id in &self.schedule[schedule.clone()] {
            for slot in &mut self.slots[self.nodes[id.0].outputs.clone()] {
                publish(slot);
            }
        }
        match &self.triggers[context.trigger.0].projection {
            Projection::All => {
                work.output_scans = 1;
                work.output_writes = project_all(&self.exports, &self.slots, &mut self.outputs);
            }
            Projection::Selected(range) => {
                for &index in &self.selected_exports[range.clone()] {
                    self.outputs[index] = self.slots[self.exports[index]].committed;
                    work.output_writes += 1;
                }
            }
        }
        self.last_work = Some(work);
        swap(&mut self.events, &mut self.pending_events);
        self.last = Some(context);
        self.seed_locked = true;
        if self.has_faults {
            let mut changed = false;
            for &id in &self.schedule[schedule] {
                changed |= self.faults[id.0].own.take().is_some();
            }
            if changed {
                self.recompute_diagnostics();
            }
        }
        Ok(self.snapshot())
    }

    // Only the exceptional path walks structural dependencies. This includes
    // delay edges and terminates even for feedback cycles: each node is marked
    // at most once. No temporary allocation or unbounded history is retained.
    fn recompute_diagnostics(&mut self) {
        self.has_faults = false;
        for (index, state) in self.faults.iter_mut().enumerate() {
            state.cause = state.own.map(|_| NodeId(index));
            self.has_faults |= state.own.is_some();
        }
        loop {
            let mut changed = false;
            for index in 0..self.nodes.len() {
                if self.faults[index].cause.is_some() {
                    continue;
                }
                let inputs = &self.bindings[self.nodes[index].inputs.clone()];
                let cause = self.nodes.iter().enumerate().find_map(|(producer, node)| {
                    self.faults[producer]
                        .cause
                        .filter(|_| inputs.iter().any(|slot| node.outputs.contains(slot)))
                });
                if let Some(cause) = cause {
                    self.faults[index].cause = Some(cause);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn stage_node(&mut self, id: NodeId, context: &StepContext) -> Result<(), StageFailure> {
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
                // This covers process only, not the infallible commit or
                // checkpoint contracts. Trusted kernels must not mutate
                // committed state or perform external effects while staging.
                let kernel_result = catch_unwind(AssertUnwindSafe(|| {
                    kernel.stage(context, self.seed, &mut io)
                }))
                .map_err(StageFailure::Unwind)?;
                // A plugin cannot suppress a bound violation by ignoring an
                // output/sink Result, or by returning a different error.
                if let Some(fault) = io.fault {
                    return Err(StageFailure::Kernel(fault));
                }
                kernel_result.map_err(StageFailure::Kernel)?;
                io.finish().map_err(StageFailure::Kernel)
            }
            Execution::Delay { previous } => {
                self.slots[node.outputs.start].staged = Some(*previous);
                Ok(())
            }
        }
    }
}

fn checkpoint_vec<T>(length: usize) -> Result<Vec<T>, CheckpointError> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(length)
        .map_err(|_| CheckpointError::Allocation)?;
    Ok(result)
}

fn publish(slot: &mut Slot) {
    slot.committed = slot.staged.take().expect("completed slot");
}

fn project_all(exports: &[usize], slots: &[Slot], outputs: &mut [Value]) -> usize {
    for (output, &slot) in outputs.iter_mut().zip(exports) {
        *output = slots[slot].committed;
    }
    outputs.len()
}

#[derive(Clone, Copy)]
enum Resolved {
    Input(usize),
    Node { index: usize, port: usize },
}

impl Resolved {
    fn affected(self, trigger: usize, clocks: &[usize], nodes: &[bool]) -> bool {
        match self {
            Self::Input(input) => clocks[input] == trigger,
            Self::Node { index, .. } => nodes[index],
        }
    }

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
    compile_internal(registry, spec, admission, &[], 0)
}

pub(crate) fn compile_internal(
    registry: &Registry,
    spec: &GraphSpec<'_>,
    admission: Admission,
    binding_identity: &[u8],
    bound_token: u64,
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
    let (plan_hash, identity_len, _) = fingerprint(
        spec,
        definitions
            .iter()
            .map(|node| (&node.manifest, &node.contract)),
        None,
    );
    let identity_len = add(
        identity_len.ok_or_else(size_overflow)?,
        binding_identity.len(),
    )?;
    memory.add::<u8>(identity_len)?;
    if bound_token != 0 {
        memory.add::<Value>(spec.inputs.len())?;
    }
    memory.add::<Trigger>(spec.triggers.len())?;
    memory.add::<usize>(spec.inputs.len())?;
    memory.add::<Node>(definitions.len())?;
    memory.add::<FaultState>(definitions.len())?;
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
    let mut selected_count = 0;
    let mut max_events = 0;
    let mut affected = vec![false; definitions.len()];
    for trigger in 0..spec.triggers.len() {
        let mut events = 0;
        for id in affected_nodes(trigger, &order, &definitions, &input_clocks, &mut affected) {
            count = add(count, 1)?;
            events = add(events, definitions[id.0].contract.max_events)?;
        }
        let writes = exports
            .iter()
            .filter(|source| source.affected(trigger, &input_clocks, &affected))
            .count();
        if writes < exports.len() {
            selected_count = add(selected_count, writes)?;
        }
        max_events = max_events.max(events);
    }
    memory.add::<NodeId>(count)?;
    memory.add::<usize>(selected_count)?;
    memory.add::<Event>(max_events)?;
    memory.add::<Event>(max_events)?;
    admission.check(add(memory.0, kernel_bytes)?)?;

    let identity_buffer = reserve(identity_len)?;
    let (_, _, identity) = fingerprint(
        spec,
        definitions
            .iter()
            .map(|node| (&node.manifest, &node.contract)),
        Some(identity_buffer),
    );
    let mut identity = identity.expect("identity buffer supplied");
    identity.extend_from_slice(binding_identity);
    let mut plan = Plan {
        generation: spec.generation,
        plan_hash,
        identity,
        bound_token,
        bound_values: reserve(if bound_token == 0 {
            0
        } else {
            spec.inputs.len()
        })?,
        seed: RunSeed::default(),
        seed_locked: false,
        nodes: reserve(definitions.len())?,
        bindings: reserve(binding_count)?,
        triggers: reserve(spec.triggers.len())?,
        trigger_inputs: reserve(spec.inputs.len())?,
        schedule: reserve(count)?,
        slots: reserve(slot_count)?,
        slot_types: reserve(slot_count)?,
        exports: reserve(exports.len())?,
        selected_exports: reserve(selected_count)?,
        outputs: reserve(exports.len())?,
        events: reserve(max_events)?,
        pending_events: reserve(max_events)?,
        scratch: reserve(scratch_words)?,
        faults: reserve(definitions.len())?,
        has_faults: false,
        last: None,
        last_work: None,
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
        .extend(exports.iter().map(|source| source.slot(&bases)));
    plan.scratch.resize(scratch_words, 0);
    plan.faults.resize(definitions.len(), FaultState::default());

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
        // Keep the contiguous copy when every export participates. Otherwise
        // store positions, not slots: the same slot can be exported repeatedly.
        let dirty = |source: &Resolved| source.affected(trigger, &input_clocks, &affected);
        let projection = if !exports.is_empty() && exports.iter().all(dirty) {
            Projection::All
        } else {
            let start = plan.selected_exports.len();
            plan.selected_exports.extend(
                exports
                    .iter()
                    .enumerate()
                    .filter_map(|(index, source)| dirty(source).then_some(index)),
            );
            Projection::Selected(start..plan.selected_exports.len())
        };
        plan.triggers.push(Trigger {
            inputs: input_start..plan.trigger_inputs.len(),
            schedule: schedule_start..plan.schedule.len(),
            projection,
            max_events: events,
        });
    }
    plan.outputs.resize(plan.exports.len(), Value::Missing);
    project_all(&plan.exports, &plan.slots, &mut plan.outputs);
    plan.allocated_bytes = add(plan_bytes, actual_kernel_bytes)?;
    Ok(plan)
}

impl Plan {
    fn storage_bytes(&self) -> Result<usize, CompileError> {
        let mut size = Memory(0);
        size.vec(&self.identity)?;
        size.vec(&self.bound_values)?;
        size.vec(&self.nodes)?;
        size.vec(&self.bindings)?;
        size.vec(&self.triggers)?;
        size.vec(&self.trigger_inputs)?;
        size.vec(&self.schedule)?;
        size.vec(&self.slots)?;
        size.vec(&self.slot_types)?;
        size.vec(&self.exports)?;
        size.vec(&self.selected_exports)?;
        size.vec(&self.outputs)?;
        size.vec(&self.events)?;
        size.vec(&self.pending_events)?;
        size.vec(&self.scratch)?;
        size.vec(&self.faults)?;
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
                && node
                    .sources
                    .iter()
                    .any(|source| source.affected(trigger, input_clocks, affected)));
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
