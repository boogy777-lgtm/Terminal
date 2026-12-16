use crate::*;
use std::{collections::BTreeMap, mem::size_of};

/// Extension point for portable numerical blocks. The runtime cannot sandbox
/// Rust plugins: they must be deterministic, avoid external side effects,
/// and obey their memory, scratch and output bounds.
pub trait Kernel: Send + 'static {
    type State: Send + 'static;
    /// A fixed-size staged change: no owned heap, external effects or drop work.
    type Change: Copy + Send + 'static;

    /// Read committed state and compute a change. E.g. a ring update carries
    /// the replacement element and cursor, not a clone of the window.
    fn process(
        &self,
        state: &Self::State,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Self::Change, KernelFault>;

    /// Opt in to the controlled run seed without breaking existing kernels.
    fn process_seeded(
        &self,
        state: &Self::State,
        context: &StepContext,
        _seed: RunSeed,
        io: &mut KernelIo<'_>,
    ) -> Result<Self::Change, KernelFault> {
        self.process(state, context, io)
    }

    /// Infallible, allocation-free apply of a successfully staged change.
    /// Neither this nor `process` may change the retained capacities.
    fn commit(&self, state: &mut Self::State, change: Self::Change);

    /// All nested retained heap storage in the kernel and its state, using
    /// allocated capacities, not lengths. Return `None` on size overflow.
    fn retained_heap_bytes(&self, state: &Self::State) -> Option<usize>;
}

/// Opt-in checkpoint codec over the kernel's concrete state type.
/// All operations are mandatory; register with `new_checkpointable`.
pub trait CheckpointKernel: Kernel {
    /// Fixed byte length for this prepared instance; it must not change.
    fn checkpoint_size(&self, state: &Self::State) -> usize;
    fn write_checkpoint(
        &self,
        state: &Self::State,
        output: &mut [u8],
    ) -> Result<(), CheckpointFault>;

    /// Must be side-effect free. Called on every node before any restore.
    fn validate_checkpoint(&self, state: &Self::State, input: &[u8])
        -> Result<(), CheckpointFault>;

    /// Infallible and allocation-free for bytes accepted by validation.
    fn restore_checkpoint(&self, state: &mut Self::State, input: &[u8]);
}

pub trait Factory {
    fn manifest(&self) -> ModuleManifest;
    /// Validate parameters and declare storage bounds before preparation.
    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String>;
    /// Called only for instant nodes, after admission. Structural Delay
    /// factories declare a clocked slot and require no kernel allocation.
    fn prepare(&self, _parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        Err("instant module has no kernel".into())
    }
}

#[derive(Default)]
pub struct Registry {
    factories: BTreeMap<&'static str, BTreeMap<u32, Box<dyn Factory>>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read the manifest of the currently registered implementation.
    pub fn manifest(&self, module: ModuleRef<'_>) -> Option<ModuleManifest> {
        self.resolve(module).ok().map(|factory| factory.manifest())
    }

    pub fn register(&mut self, factory: impl Factory + 'static) -> Result<(), CompileError> {
        let manifest = factory.manifest();
        let key = manifest.module;
        if key.id.is_empty()
            || key.version == 0
            || manifest.state_version == 0
            || manifest.build.is_empty()
        {
            return Err(CompileError::new(
                "registry",
                CompileErrorKind::InvalidDefinition("module identity"),
            ));
        }
        match self.factories.entry(key.id).or_default().entry(key.version) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(Box::new(factory));
                Ok(())
            }
            std::collections::btree_map::Entry::Occupied(_) => Err(CompileError::new(
                format!("registry.{}@{}", key.id, key.version),
                CompileErrorKind::DuplicateId,
            )),
        }
    }

    pub(crate) fn resolve(&self, module: ModuleRef<'_>) -> Result<&dyn Factory, CompileErrorKind> {
        self.factories
            .get(module.id)
            .ok_or(CompileErrorKind::UnknownModule)?
            .get(&module.version)
            .map(Box::as_ref)
            .ok_or(CompileErrorKind::UnknownVersion)
    }
}

pub struct PreparedKernel {
    pub(crate) runtime: Box<dyn ErasedKernel>,
    pub(crate) bytes: usize,
}

impl PreparedKernel {
    pub const fn inline_storage_bytes<K: Kernel>() -> usize {
        size_of::<Instance<K>>()
    }

    pub fn new<K: Kernel>(kernel: K, state: K::State) -> Result<Self, String> {
        Self::new_inner(kernel, state, None)
    }

    pub fn new_checkpointable<K: CheckpointKernel>(
        kernel: K,
        state: K::State,
    ) -> Result<Self, String> {
        Self::new_inner(
            kernel,
            state,
            Some(CheckpointFns {
                size: K::checkpoint_size,
                write: K::write_checkpoint,
                validate: K::validate_checkpoint,
                restore: K::restore_checkpoint,
            }),
        )
    }

    fn new_inner<K: Kernel>(
        kernel: K,
        state: K::State,
        checkpoint: Option<CheckpointFns<K>>,
    ) -> Result<Self, String> {
        let bytes = kernel
            .retained_heap_bytes(&state)
            .and_then(|heap| heap.checked_add(Self::inline_storage_bytes::<K>()))
            .ok_or_else(|| "kernel retained size overflow".to_string())?;
        Ok(Self {
            runtime: Box::new(Instance {
                kernel,
                state,
                pending: None,
                checkpoint,
            }),
            bytes,
        })
    }
}

pub(crate) trait ErasedKernel: Send {
    fn stage(
        &mut self,
        context: &StepContext,
        seed: RunSeed,
        io: &mut KernelIo<'_>,
    ) -> Result<(), KernelFault>;
    fn commit(&mut self);
    fn abort(&mut self);
    fn checkpoint_size(&self) -> Option<usize>;
    fn write_checkpoint(&self, output: &mut [u8]) -> Result<(), CheckpointFault>;
    fn validate_checkpoint(&self, input: &[u8]) -> Result<(), CheckpointFault>;
    fn restore_checkpoint(&mut self, input: &[u8]);
}

struct Instance<K: Kernel> {
    kernel: K,
    state: K::State,
    pending: Option<K::Change>,
    checkpoint: Option<CheckpointFns<K>>,
}

type WriteCheckpoint<K> = fn(&K, &<K as Kernel>::State, &mut [u8]) -> Result<(), CheckpointFault>;
type ValidateCheckpoint<K> = fn(&K, &<K as Kernel>::State, &[u8]) -> Result<(), CheckpointFault>;

struct CheckpointFns<K: Kernel> {
    size: fn(&K, &K::State) -> usize,
    write: WriteCheckpoint<K>,
    validate: ValidateCheckpoint<K>,
    restore: fn(&K, &mut K::State, &[u8]),
}

impl<K: Kernel> ErasedKernel for Instance<K> {
    fn stage(
        &mut self,
        context: &StepContext,
        seed: RunSeed,
        io: &mut KernelIo<'_>,
    ) -> Result<(), KernelFault> {
        self.pending = Some(self.kernel.process_seeded(&self.state, context, seed, io)?);
        Ok(())
    }

    fn commit(&mut self) {
        self.kernel.commit(
            &mut self.state,
            self.pending.take().expect("prepared change"),
        );
    }

    fn abort(&mut self) {
        self.pending = None;
    }

    fn checkpoint_size(&self) -> Option<usize> {
        self.checkpoint
            .as_ref()
            .map(|codec| (codec.size)(&self.kernel, &self.state))
    }

    fn write_checkpoint(&self, output: &mut [u8]) -> Result<(), CheckpointFault> {
        let codec = self
            .checkpoint
            .as_ref()
            .ok_or(CheckpointFault::Unsupported)?;
        (codec.write)(&self.kernel, &self.state, output)
    }

    fn validate_checkpoint(&self, input: &[u8]) -> Result<(), CheckpointFault> {
        let codec = self
            .checkpoint
            .as_ref()
            .ok_or(CheckpointFault::Unsupported)?;
        (codec.validate)(&self.kernel, &self.state, input)
    }

    fn restore_checkpoint(&mut self, input: &[u8]) {
        let codec = self
            .checkpoint
            .as_ref()
            .expect("validated checkpoint codec");
        (codec.restore)(&self.kernel, &mut self.state, input);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Slot {
    pub(crate) committed: Value,
    pub(crate) staged: Option<Value>,
}

impl Slot {
    pub(crate) fn read(&self) -> Value {
        self.staged.unwrap_or(self.committed)
    }
}

/// One evaluation's borrowed slots, derived-event sink and reusable scratch.
pub struct KernelIo<'a> {
    pub(crate) node: NodeId,
    pub(crate) slots: &'a [Slot],
    pub(crate) inputs: &'a [usize],
    pub(crate) outputs: &'a mut [Slot],
    pub(crate) output_types: &'a [PortType],
    pub(crate) events: &'a mut Vec<Event>,
    pub(crate) event_start: usize,
    pub(crate) max_events: usize,
    pub(crate) scratch: &'a mut [u64],
    pub(crate) fault: Option<KernelFault>,
}

impl KernelIo<'_> {
    pub fn input(&mut self, index: usize) -> Result<Value, KernelFault> {
        match self.inputs.get(index) {
            Some(&slot) => Ok(self.slots[slot].read()),
            None => self.reject(KernelFault::InputIndex(index)),
        }
    }

    pub fn output(&mut self, index: usize, value: Value) -> Result<(), KernelFault> {
        let Some(slot) = self.outputs.get_mut(index) else {
            return self.reject(KernelFault::OutputIndex(index));
        };
        if !self.output_types[index].accepts(value) {
            return self.reject(KernelFault::OutputType(index));
        }
        if slot.staged.is_some() {
            return self.reject(KernelFault::DuplicateOutput(index));
        }
        slot.staged = Some(value);
        Ok(())
    }

    pub fn emit(&mut self, code: u32, detail: i64) -> Result<(), KernelFault> {
        if self.events.len() - self.event_start >= self.max_events
            || self.events.len() == self.events.capacity()
        {
            return self.reject(KernelFault::OutputOverflow {
                limit: self.max_events,
            });
        }
        self.events.push(Event {
            node: self.node,
            code,
            detail,
        });
        Ok(())
    }

    pub fn scratch(&mut self) -> &mut [u64] {
        self.scratch
    }

    pub(crate) fn finish(&self) -> Result<(), KernelFault> {
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        if let Some(index) = self.outputs.iter().position(|slot| slot.staged.is_none()) {
            return Err(KernelFault::MissingOutput(index));
        }
        Ok(())
    }

    fn reject<T>(&mut self, fault: KernelFault) -> Result<T, KernelFault> {
        self.fault.get_or_insert(fault);
        Err(fault)
    }
}

/// Optional registered temporal primitive for an explicit next-clock edge.
pub struct DelayFactory;

impl DelayFactory {
    pub const MODULE: ModuleRef<'static> = ModuleRef {
        id: "graph.delay",
        version: 1,
    };
}

impl Factory for DelayFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: Self::MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "terminal-graph.delay.v1",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        if parameters.len() != 2 {
            return Err("delay requires type and initial".into());
        }
        let ty = parameters
            .iter()
            .find(|parameter| parameter.name == "type")
            .map(|parameter| parameter.value);
        let initial = parameters
            .iter()
            .find(|parameter| parameter.name == "initial")
            .map(|parameter| parameter.value);
        match (ty, initial) {
            (Some(Param::Port(ty)), Some(Param::Value(initial))) => Ok(NodeContract {
                inputs: vec![Port { name: "next", ty }],
                outputs: vec![Port {
                    name: "previous",
                    ty,
                }],
                timing: Timing::Delay { initial },
                warmup_events: 0,
                storage_bytes: 0,
                scratch_words: 0,
                max_events: 0,
            }),
            _ => Err("delay requires a port type and an initial value".into()),
        }
    }
}
