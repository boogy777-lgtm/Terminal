use std::{error::Error, fmt};
pub use terminal_domain::multiscale::Interval;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scalar {
    I64,
    F64,
    Bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    None,
    Count,
    Percent,
    FixedPrice { currency: [u8; 3], scale: u8 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Timeframe {
    Event,
    Bars { interval: Interval, confirmed: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PortType {
    pub scalar: Scalar,
    pub unit: Unit,
    pub timeframe: Timeframe,
}

impl PortType {
    pub(crate) fn valid(self) -> bool {
        !matches!(self.unit, Unit::FixedPrice { scale: 19.., .. })
            && !matches!(
                self.timeframe,
                Timeframe::Bars {
                    interval: Interval::Minutes(0),
                    ..
                }
            )
    }

    pub(crate) fn accepts(self, value: Value) -> bool {
        match (self.scalar, value) {
            (_, Value::Missing) | (Scalar::I64, Value::I64(_)) | (Scalar::Bool, Value::Bool(_)) => {
                true
            }
            (Scalar::F64, Value::F64(value)) => value.is_finite(),
            _ => false,
        }
    }
}

/// Missing (including warmup) is distinct from any numerical value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Missing,
    I64(i64),
    F64(f64),
    Bool(bool),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Port {
    pub name: &'static str,
    pub ty: PortType,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Param<'a> {
    Int(i64),
    Port(PortType),
    Text(&'a str),
    Value(Value),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parameter<'a> {
    pub name: &'a str,
    pub value: Param<'a>,
}

pub const MODULE_API_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ModuleRef<'a> {
    pub id: &'a str,
    pub version: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModuleManifest {
    pub module: ModuleRef<'static>,
    pub api_version: u32,
    pub state_version: u32,
    pub build: &'static str,
    pub capabilities: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Timing {
    Instant,
    /// One input and one identically typed output, clocked by this node's
    /// explicit trigger. Capture runs after the instant schedule.
    Delay {
        initial: Value,
    },
}

#[derive(Debug)]
pub struct NodeContract {
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
    pub timing: Timing,
    pub warmup_events: usize,
    /// Upper bound including typed wrapper and nested, retained heap storage.
    pub storage_bytes: usize,
    pub scratch_words: usize,
    pub max_events: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TriggerKind {
    BarClose,
    Quote,
    News,
    Calendar,
    Timer,
    Research,
}

#[derive(Clone, Copy, Debug)]
pub struct TriggerSpec<'a> {
    pub id: &'a str,
    pub kind: TriggerKind,
}

#[derive(Clone, Copy, Debug)]
pub struct InputSpec<'a> {
    pub id: &'a str,
    pub trigger: &'a str,
    pub ty: PortType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    Input(&'a str),
    Node { id: &'a str, port: &'a str },
}

#[derive(Clone, Copy, Debug)]
pub struct Binding<'a> {
    pub port: &'a str,
    pub source: Source<'a>,
}

#[derive(Debug)]
pub struct NodeSpec<'a> {
    pub id: &'a str,
    pub module: ModuleRef<'a>,
    pub parameters: &'a [Parameter<'a>],
    pub bindings: &'a [Binding<'a>],
    pub trigger: Option<&'a str>,
}

#[derive(Debug)]
pub struct GraphSpec<'a> {
    pub generation: u64,
    pub triggers: &'a [TriggerSpec<'a>],
    pub inputs: &'a [InputSpec<'a>],
    pub nodes: &'a [NodeSpec<'a>],
    pub outputs: &'a [Source<'a>],
    pub capabilities: &'a [&'a str],
}

impl GraphSpec<'_> {
    /// Resolve once on the configuration boundary, not for each event.
    pub fn trigger_id(&self, external_id: &str) -> Option<TriggerId> {
        self.triggers
            .iter()
            .position(|trigger| trigger.id == external_id)
            .map(TriggerId)
    }
}

/// Runtime handles are local to the compiled generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TriggerId(pub usize);

/// Dense node index in the prepared graph, in configuration order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NodeId(pub usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Live,
    Replay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StepContext {
    pub trigger: TriggerId,
    /// Strictly increasing position in this plan run.
    pub sequence: u64,
    /// Stable journal record identity, set only by the candle adapter.
    pub journal_record: Option<std::num::NonZeroU64>,
    pub time: i64,
    pub revision: u64,
    pub generation: u64,
    pub mode: Mode,
}

/// Identity of a graph evaluation within one caller-owned input stream.
///
/// The owner must use a stable generation and a nonzero, unique cause for
/// that stream. Ordinary plans use their monotonically increasing sequence;
/// candle journal replay may supply a separate stable record. Different streams
/// require an external namespace. An identity alone does not assert a commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct EvaluationId {
    pub generation: u64,
    pub sequence: u64,
}

impl StepContext {
    pub fn evaluation_id(self) -> EvaluationId {
        EvaluationId {
            generation: self.generation,
            sequence: self
                .journal_record
                .map_or(self.sequence, |record| record.get()),
        }
    }
}

/// Controlled seed shared by every invocation in one plan run.
/// Version 1 identifies the seed contract, not a particular random algorithm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunSeed {
    pub version: u32,
    pub value: u64,
}

impl Default for RunSeed {
    fn default() -> Self {
        Self {
            version: 1,
            value: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeedError {
    UnsupportedVersion(u32),
    AlreadyStarted,
}

impl fmt::Display for SeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "graph seed rejected: {self:?}")
    }
}

impl Error for SeedError {}

/// Numeric plugin diagnostics; interpretation belongs to the module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckpointFault {
    Unsupported,
    Invalid { code: u32 },
}

impl fmt::Display for CheckpointFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "checkpoint fault: {self:?}")
    }
}

impl Error for CheckpointFault {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CheckpointError {
    Unsupported {
        node: NodeId,
    },
    Kernel {
        node: NodeId,
        fault: CheckpointFault,
    },
    Incompatible,
    Budget {
        required: usize,
        limit: usize,
    },
    SizeOverflow,
    Allocation,
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "graph checkpoint rejected: {self:?}")
    }
}

impl Error for CheckpointError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel { fault, .. } => Some(fault),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    pub node: NodeId,
    pub code: u32,
    pub detail: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KernelFault {
    Rejected { code: u32, detail: i64 },
    InputIndex(usize),
    OutputIndex(usize),
    OutputType(usize),
    DuplicateOutput(usize),
    MissingOutput(usize),
    OutputOverflow { limit: usize },
}

impl fmt::Display for KernelFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "kernel fault: {self:?}")
    }
}

impl Error for KernelFault {}

/// Failures observed while staging a trusted kernel. An unwind is reported
/// before its original panic payload is resumed to the caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeFault {
    Kernel(KernelFault),
    Unwind,
}

/// Dependency status is structural: a dependent can still hold its last
/// committed output, and this status does not mean it ran in the failed step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeDiagnostic {
    Healthy,
    Failed {
        context: StepContext,
        fault: NodeFault,
    },
    Dependent {
        node: NodeId,
        context: StepContext,
        fault: NodeFault,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StepError {
    /// Ordinary plan entry points cannot override the evaluation cause.
    ExplicitCauseNotAllowed,
    /// A journal record identity must be nonzero.
    InvalidCause,
    /// Positional evaluation is unavailable for an explicitly bound plan.
    BoundInputsRequired,
    /// A handle is foreign, stale, duplicated, or not at this trigger's slot.
    InvalidSeriesHandle {
        index: usize,
    },
    WrongGeneration {
        expected: u64,
        actual: u64,
    },
    InvalidSequence {
        previous: Option<u64>,
        incoming: u64,
    },
    UnknownTrigger(TriggerId),
    InputCount {
        expected: usize,
        actual: usize,
    },
    InputType {
        index: usize,
        expected: PortType,
    },
    Backpressure {
        available: usize,
        required: usize,
    },
    Kernel {
        node: NodeId,
        fault: KernelFault,
    },
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "graph step rejected: {self:?}")
    }
}

impl Error for StepError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel { fault, .. } => Some(fault),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompileErrorKind {
    InvalidDefinition(&'static str),
    DuplicateId,
    UnknownModule,
    UnknownVersion,
    IncompatibleApi {
        expected: u32,
        actual: u32,
    },
    MissingCapability(&'static str),
    InvalidParameter(String),
    UnknownBinding,
    PortMismatch {
        expected: PortType,
        actual: PortType,
    },
    InstantCycle,
    SizeOverflow,
    Budget {
        required: usize,
        limit: usize,
    },
    Allocation,
    FactoryStorage {
        declared: usize,
        actual: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompileError {
    pub path: String,
    pub kind: CompileErrorKind,
}

impl CompileError {
    pub(crate) fn new(path: impl Into<String>, kind: CompileErrorKind) -> Self {
        Self {
            path: path.into(),
            kind,
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            CompileErrorKind::InvalidParameter(message) => write!(f, "{}: {message}", self.path),
            other => write!(f, "{}: {other:?}", self.path),
        }
    }
}

impl Error for CompileError {}

/// Graph-owned heap bytes plus concurrently retained artifacts reported by the owner.
/// Does not include allocator metadata, caller configuration, or compiler temporaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Admission {
    pub limit_bytes: usize,
    pub active_bytes: usize,
    pub replay_buffer_bytes: usize,
    pub retained_snapshot_bytes: usize,
}

impl Admission {
    pub const fn new(limit_bytes: usize) -> Self {
        Self {
            limit_bytes,
            active_bytes: 0,
            replay_buffer_bytes: 0,
            retained_snapshot_bytes: 0,
        }
    }

    /// Bytes available to the candidate after accounting for the retained artifacts.
    pub fn remaining(self) -> Result<usize, CompileError> {
        self.remaining_after(0)
    }

    pub(crate) fn check(self, candidate_bytes: usize) -> Result<(), CompileError> {
        self.remaining_after(candidate_bytes).map(|_| ())
    }

    fn remaining_after(self, candidate_bytes: usize) -> Result<usize, CompileError> {
        let required = candidate_bytes
            .checked_add(self.active_bytes)
            .and_then(|n| n.checked_add(self.replay_buffer_bytes))
            .and_then(|n| n.checked_add(self.retained_snapshot_bytes))
            .ok_or_else(|| CompileError::new("budget", CompileErrorKind::SizeOverflow))?;
        self.limit_bytes.checked_sub(required).ok_or_else(|| {
            CompileError::new(
                "budget",
                CompileErrorKind::Budget {
                    required,
                    limit: self.limit_bytes,
                },
            )
        })
    }
}
