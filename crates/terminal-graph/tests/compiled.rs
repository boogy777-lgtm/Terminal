//! Round 8, graph admission/transaction guards; Rust workspace toolchain.
//! Repro: cargo test --offline --locked -p terminal-graph -j 2
use std::{cell::Cell, mem::size_of};
use terminal_application::Ema;
use terminal_graph::*;

const COUNT: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
const MEAN: PortType = PortType {
    scalar: Scalar::F64,
    ..COUNT
};
const RING: ModuleRef<'static> = ModuleRef {
    id: "external.rolling_mean",
    version: 1,
};
const GUARD: ModuleRef<'static> = ModuleRef {
    id: "external.guarded_sink",
    version: 1,
};
const TRIGGERS: &[TriggerSpec<'static>] = &[
    TriggerSpec {
        id: "sample",
        kind: TriggerKind::BarClose,
    },
    TriggerSpec {
        id: "clock",
        kind: TriggerKind::Timer,
    },
];
const INPUTS: &[InputSpec<'static>] = &[InputSpec {
    id: "source",
    trigger: "sample",
    ty: COUNT,
}];
const RING_BINDINGS: &[Binding<'static>] = &[Binding {
    port: "input",
    source: Source::Input("source"),
}];
const WINDOW3: &[Parameter<'static>] = &[Parameter {
    name: "window",
    value: Param::Int(3),
}];
const RING_OUT: Source<'static> = Source::Node {
    id: "ring",
    port: "mean",
};
const GUARD_OUT: Source<'static> = Source::Node {
    id: "sink",
    port: "checked",
};

struct RollingFactory {
    version: u32,
    api: u32,
    omit_heap_in_contract: bool,
    spare_values: usize,
    scratch_words: usize,
}

impl RollingFactory {
    fn new(version: u32) -> Self {
        Self {
            version,
            api: MODULE_API_VERSION,
            omit_heap_in_contract: false,
            spare_values: 0,
            scratch_words: 1,
        }
    }

    fn width(parameters: &[Parameter<'_>]) -> Result<usize, String> {
        match parameters {
            [Parameter {
                name: "window",
                value: Param::Int(size @ 1..=64),
            }] => Ok(*size as usize),
            _ => Err("window must be an integer in 1..=64".into()),
        }
    }
}

impl Factory for RollingFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: ModuleRef {
                version: self.version,
                ..RING
            },
            api_version: self.api,
            state_version: 1,
            build: "test.fixture.ring.v1",
            capabilities: &["numeric"],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        let width = Self::width(parameters)?;
        Ok(NodeContract {
            inputs: vec![Port {
                name: "input",
                ty: COUNT,
            }],
            outputs: vec![Port {
                name: "mean",
                ty: MEAN,
            }],
            timing: Timing::Instant,
            warmup_events: width,
            storage_bytes: PreparedKernel::inline_storage_bytes::<Rolling>()
                + if self.omit_heap_in_contract {
                    0
                } else {
                    (width + self.spare_values) * size_of::<i64>()
                },
            scratch_words: self.scratch_words,
            max_events: 1,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        let width = Self::width(parameters)?;
        let mut values = Vec::with_capacity(width + self.spare_values);
        values.resize(width, 0);
        PreparedKernel::new(
            Rolling {
                scratch_words: self.scratch_words,
                scratch_address: Cell::new(None),
            },
            Ring {
                storage_at_prepare: (values.as_ptr().addr(), values.capacity()),
                values,
                head: 0,
                filled: 0,
                sum: 0,
            },
        )
    }
}

struct Rolling {
    scratch_words: usize,
    scratch_address: Cell<Option<usize>>,
}

struct Ring {
    values: Vec<i64>,
    storage_at_prepare: (usize, usize),
    head: usize,
    filled: usize,
    sum: i128,
}

#[derive(Clone, Copy)]
struct RingChange {
    value: i64,
    filled: usize,
    sum: i128,
}

impl Kernel for Rolling {
    type State = Ring;
    type Change = Option<RingChange>;

    fn process(
        &self,
        state: &Ring,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Self::Change, KernelFault> {
        assert_eq!(
            (state.values.as_ptr().addr(), state.values.capacity()),
            state.storage_at_prepare,
            "retain the prepared window backing storage"
        );
        let scratch = io.scratch();
        let address = scratch.as_ptr().addr();
        assert_eq!(scratch.len(), self.scratch_words);
        assert_eq!(
            self.scratch_address
                .replace(Some(address))
                .unwrap_or(address),
            address
        );
        assert!(
            scratch.iter().all(|&word| word == 0),
            "scratch cleared before reuse"
        );
        scratch.fill(context.sequence);
        let Value::I64(value) = io.input(0)? else {
            io.output(0, Value::Missing)?;
            return Ok(None);
        };
        let width = state.values.len();
        let filled = (state.filled + 1).min(width);
        let sum = state.sum - i128::from(state.values[state.head]) + i128::from(value);
        io.output(
            0,
            if filled == width {
                Value::F64(sum as f64 / width as f64)
            } else {
                Value::Missing
            },
        )?;
        io.emit(10, value)?;
        Ok(Some(RingChange { value, filled, sum }))
    }

    fn commit(&self, state: &mut Ring, change: Self::Change) {
        if let Some(change) = change {
            state.values[state.head] = change.value;
            state.head = (state.head + 1) % state.values.len();
            state.filled = change.filled;
            state.sum = change.sum;
        }
    }

    fn retained_heap_bytes(&self, state: &Ring) -> Option<usize> {
        state.values.capacity().checked_mul(size_of::<i64>())
    }
}

struct Guard;

impl Factory for Guard {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: GUARD,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "test.fixture.guard.v1",
            capabilities: &[],
        }
    }

    fn describe(&self, _: &[Parameter<'_>]) -> Result<NodeContract, String> {
        Ok(NodeContract {
            inputs: vec![Port {
                name: "input",
                ty: MEAN,
            }],
            outputs: vec![Port {
                name: "checked",
                ty: MEAN,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<Guard>(),
            scratch_words: 0,
            max_events: 1,
        })
    }

    fn prepare(&self, _: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(Self, 0)
    }
}

impl Kernel for Guard {
    type State = i64;
    type Change = i64;

    fn process(
        &self,
        count: &i64,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<i64, KernelFault> {
        let value = io.input(0)?;
        io.emit(20, *count + 1)?;
        match context.revision {
            1 => {
                let _ = io.emit(21, *count + 1);
            } // Deliberately ignore overflow.
            2 => {
                return Err(KernelFault::Rejected {
                    code: 22,
                    detail: *count,
                })
            }
            3 => return Ok(*count + 1), // Deliberately omit a required output.
            _ => {}
        }
        io.output(0, value)?;
        Ok(*count + 1)
    }

    fn commit(&self, count: &mut i64, change: i64) {
        *count = change;
    }

    fn retained_heap_bytes(&self, _: &i64) -> Option<usize> {
        Some(0)
    }
}

fn ring<'a>(parameters: &'a [Parameter<'a>]) -> NodeSpec<'a> {
    NodeSpec {
        id: "ring",
        module: RING,
        parameters,
        bindings: RING_BINDINGS,
        trigger: None,
    }
}

fn sink<'a>(bindings: &'a [Binding<'a>]) -> NodeSpec<'a> {
    NodeSpec {
        id: "sink",
        module: GUARD,
        parameters: &[],
        bindings,
        trigger: None,
    }
}

fn graph<'a>(nodes: &'a [NodeSpec<'a>], outputs: &'a [Source<'a>]) -> GraphSpec<'a> {
    GraphSpec {
        generation: 7,
        triggers: TRIGGERS,
        inputs: INPUTS,
        nodes,
        outputs,
        capabilities: &["numeric"],
    }
}

fn context(sequence: u64) -> StepContext {
    StepContext {
        sequence,
        generation: 7,
        trigger: TriggerId(0),
        time: 123,
        revision: 0,
        mode: Mode::Live,
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    registry.register(RollingFactory::new(1)).unwrap();
    registry.register(RollingFactory::new(2)).unwrap();
    registry.register(Guard).unwrap();
    registry
}

const BUDGET: Admission = Admission::new(64 * 1024);

#[test]
fn external_factory_reconfiguration_and_affected_schedules() {
    let registry = registry();
    // Reverse topological order: the guarded sink appears before its producer.
    let nodes = [
        sink(&[Binding {
            port: "input",
            source: RING_OUT,
        }]),
        ring(WINDOW3),
    ];
    let outputs = [GUARD_OUT, RING_OUT];
    let spec = graph(&nodes, &outputs);
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    assert_eq!(
        plan.plan_hash(),
        compile(&registry, &spec, BUDGET).unwrap().plan_hash()
    );
    assert_eq!(plan.node_warmup(NodeId(1)), Some(3));
    for (sequence, close) in [(7, 9), (8, 9), (9, 9), (10, 3)] {
        let snapshot = plan
            .step(context(sequence), &[Value::I64(close)], 2)
            .unwrap();
        assert_eq!(
            snapshot
                .events
                .iter()
                .map(|event| event.node)
                .collect::<Vec<_>>(),
            [NodeId(1), NodeId(0)]
        );
        assert_eq!(
            snapshot.values,
            match sequence {
                7 | 8 => &[Value::Missing; 2],
                9 => &[Value::F64(9.0); 2],
                _ => &[Value::F64(7.0); 2],
            }
        );
    }
    let unrelated = StepContext {
        trigger: spec.trigger_id("clock").unwrap(),
        ..context(11)
    };
    let snapshot = plan.step(unrelated, &[], 0).unwrap();
    assert_eq!(snapshot.values, &[Value::F64(7.0); 2]);
    assert!(snapshot.events.is_empty());

    // No core or code change: update the window, selected version and wiring.
    let mut replacement = [ring(&[Parameter {
        name: "window",
        value: Param::Int(1),
    }])];
    replacement[0].module.version = 2;
    let rerouted = [RING_OUT, Source::Input("source")];
    let mut next = compile(&registry, &graph(&replacement, &rerouted), BUDGET).unwrap();
    assert_ne!(next.plan_hash(), plan.plan_hash());
    assert_eq!(
        next.step(context(71), &[Value::I64(19)], 1).unwrap().values,
        &[Value::F64(19.0), Value::I64(19)]
    );
}

struct BarInterval;
const BAR_INTERVAL: ModuleRef<'static> = ModuleRef {
    id: "external.bar_interval",
    version: 1,
};
impl Factory for BarInterval {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: BAR_INTERVAL,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "test.fixture.bar_interval.v1",
            capabilities: &[],
        }
    }
    fn describe(&self, _: &[Parameter<'_>]) -> Result<NodeContract, String> {
        Ok(NodeContract {
            inputs: vec![],
            outputs: vec![Port {
                name: "interval",
                ty: PortType {
                    unit: Unit::None,
                    ..COUNT
                },
            }],
            timing: Timing::Instant,
            warmup_events: 2,
            storage_bytes: PreparedKernel::inline_storage_bytes::<Self>(),
            scratch_words: 0,
            max_events: 0,
        })
    }
    fn prepare(&self, _: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(Self, None)
    }
}
impl Kernel for BarInterval {
    type State = Option<i64>;
    type Change = i64;
    fn process(
        &self,
        previous: &Self::State,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Self::Change, KernelFault> {
        io.output(
            0,
            previous.map_or(Value::Missing, |at| Value::I64(context.time - at)),
        )?;
        Ok(context.time)
    }
    fn commit(&self, previous: &mut Self::State, time: Self::Change) {
        *previous = Some(time);
    }
    fn retained_heap_bytes(&self, _: &Self::State) -> Option<usize> {
        Some(0)
    }
}

#[test]
fn unchanged_bar_prices_advance_state_and_time_like_full_reference_replay() {
    let mut registry = registry();
    registry.register(BarInterval).unwrap();
    let nodes = [
        ring(WINDOW3),
        sink(&[Binding {
            port: "input",
            source: RING_OUT,
        }]),
        NodeSpec {
            id: "elapsed",
            module: BAR_INTERVAL,
            parameters: &[],
            bindings: &[],
            trigger: Some("sample"),
        },
    ];
    let outputs = [
        RING_OUT,
        GUARD_OUT,
        Source::Node {
            id: "elapsed",
            port: "interval",
        },
    ];
    let spec = graph(&nodes, &outputs);
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    let clock = spec.trigger_id("clock").unwrap();
    // Equal closes both complete warmup and advance an already-warm window.
    let bars = [
        (100, 90),
        (104, 90),
        (107, 90),
        (115, 120),
        (117, 120),
        (128, 120),
        (133, 98),
    ];
    for (index, &(time, close)) in bars.iter().enumerate() {
        // Full-history oracle: no incremental window, graph, or kernel state.
        let history = &bars[..=index];
        let mean = history.last_chunk::<3>().map_or(Value::Missing, |window| {
            Value::F64(window.iter().map(|&(_, price)| price).sum::<i64>() as f64 / 3.0)
        });
        let interval = history
            .last_chunk::<2>()
            .map_or(Value::Missing, |&[(previous, _), (current, _)]| {
                Value::I64(current - previous)
            });
        let expected = [mean, mean, interval];
        let bar = StepContext {
            time,
            ..context(2 * index as u64 + 1)
        };
        let snapshot = plan.step(bar, &[Value::I64(close)], 2).unwrap();
        assert_eq!(snapshot.context, Some(bar));
        assert_eq!(snapshot.values, expected, "bar {index}");
        assert_eq!(
            snapshot.events,
            [
                Event {
                    node: NodeId(0),
                    code: 10,
                    detail: close
                },
                Event {
                    node: NodeId(1),
                    code: 20,
                    detail: index as i64 + 1
                },
            ],
            "each bar must increment the committed node counter exactly once"
        );

        let timer = StepContext {
            sequence: bar.sequence + 1,
            time: time + 1,
            trigger: clock,
            ..bar
        };
        let snapshot = plan.step(timer, &[], 0).unwrap();
        assert_eq!(snapshot.values, expected, "unrelated timer at bar {index}");
        assert!(snapshot.events.is_empty());
    }
}

#[test]
fn atomic_overflow_fault_backpressure_and_retry() {
    let registry = registry();
    let nodes = [
        ring(WINDOW3),
        sink(&[Binding {
            port: "input",
            source: RING_OUT,
        }]),
    ];
    let outputs = [RING_OUT, GUARD_OUT];
    let spec = graph(&nodes, &outputs);
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    let mut reference = compile(&registry, &spec, BUDGET).unwrap();
    for (sequence, close) in [(1, 21), (2, 12)] {
        let input = [Value::I64(close)];
        plan.step(context(sequence), &input, 2).unwrap();
        reference.step(context(sequence), &input, 2).unwrap();
    }
    let input = [Value::I64(30)];
    let before = plan.snapshot().events.to_vec();
    assert_eq!(
        plan.step(context(3), &input, 0),
        Err(StepError::Backpressure {
            available: 0,
            required: 2
        })
    );
    for (revision, fault) in [
        (1, KernelFault::OutputOverflow { limit: 1 }),
        (
            2,
            KernelFault::Rejected {
                code: 22,
                detail: 2,
            },
        ),
        (3, KernelFault::MissingOutput(0)),
    ] {
        assert_eq!(
            plan.step(
                StepContext {
                    revision,
                    ..context(3)
                },
                &input,
                2
            ),
            Err(StepError::Kernel {
                node: NodeId(1),
                fault
            })
        );
        assert_eq!(
            plan.snapshot(),
            Snapshot {
                context: Some(context(2)),
                values: &[Value::Missing; 2],
                events: &before
            }
        );
    }
    assert_eq!(
        plan.step(context(3), &input, 2).unwrap(),
        reference.step(context(3), &input, 2).unwrap()
    );
    assert_eq!(plan.snapshot().values, &[Value::F64(21.0); 2]);
    assert_eq!(plan.snapshot().events[1].detail, 3);
    assert_eq!(
        plan.step(context(3), &input, 2),
        Err(StepError::InvalidSequence {
            previous: Some(3),
            incoming: 3
        })
    );
    assert_eq!(
        plan.step(context(4), &[Value::I64(3)], 2).unwrap().values,
        &[Value::F64(15.0); 2]
    );
}

fn error(registry: &Registry, spec: &GraphSpec<'_>, admission: Admission) -> CompileError {
    compile(registry, spec, admission)
        .err()
        .expect("invalid candidate unexpectedly compiled")
}

#[test]
fn addressed_diagnostics_for_ports_bindings_versions_and_cycles() {
    let mut registry = registry();
    registry
        .register(RollingFactory {
            api: 99,
            ..RollingFactory::new(3)
        })
        .unwrap();
    assert_eq!(
        registry.register(RollingFactory::new(1)).unwrap_err().kind,
        CompileErrorKind::DuplicateId
    );
    let ring_nodes = [ring(WINDOW3)];
    for ty in [
        PortType {
            scalar: Scalar::Bool,
            ..COUNT
        },
        PortType {
            unit: Unit::Percent,
            ..COUNT
        },
        PortType {
            timeframe: Timeframe::Bars {
                interval: Interval::Week,
                confirmed: false,
            },
            ..COUNT
        },
    ] {
        let inputs = [InputSpec { ty, ..INPUTS[0] }];
        let spec = GraphSpec {
            inputs: &inputs,
            ..graph(&ring_nodes, &[RING_OUT])
        };
        assert_eq!(
            error(&registry, &spec, BUDGET),
            CompileError {
                path: "nodes.ring.bindings.input".into(),
                kind: CompileErrorKind::PortMismatch {
                    expected: COUNT,
                    actual: ty
                },
            }
        );
    }
    let broken = [NodeSpec {
        bindings: &[Binding {
            port: "input",
            source: Source::Input("not-present"),
        }],
        ..ring(WINDOW3)
    }];
    assert_eq!(
        error(&registry, &graph(&broken, &[]), BUDGET).kind,
        CompileErrorKind::UnknownBinding
    );
    let no_capabilities = GraphSpec {
        capabilities: &[],
        ..graph(&ring_nodes, &[])
    };
    assert_eq!(
        error(&registry, &no_capabilities, BUDGET).kind,
        CompileErrorKind::MissingCapability("numeric")
    );
    for (module, expected) in [
        (
            ModuleRef {
                id: "unknown",
                version: 1,
            },
            CompileErrorKind::UnknownModule,
        ),
        (
            ModuleRef { version: 4, ..RING },
            CompileErrorKind::UnknownVersion,
        ),
        (
            ModuleRef { version: 3, ..RING },
            CompileErrorKind::IncompatibleApi {
                expected: MODULE_API_VERSION,
                actual: 99,
            },
        ),
    ] {
        let candidate = [NodeSpec {
            module,
            ..ring(WINDOW3)
        }];
        assert_eq!(
            error(&registry, &graph(&candidate, &[]), BUDGET),
            CompileError {
                path: "nodes.ring.module".into(),
                kind: expected
            }
        );
    }
    let instant_cycle = [sink(&[Binding {
        port: "input",
        source: GUARD_OUT,
    }])];
    assert_eq!(
        error(&registry, &graph(&instant_cycle, &[]), BUDGET),
        CompileError {
            path: "nodes.sink.bindings".into(),
            kind: CompileErrorKind::InstantCycle
        }
    );
}

#[test]
fn explicit_clocked_delay_is_the_only_feedback_cut() {
    let mut registry = registry();
    registry.register(DelayFactory).unwrap();
    let delayed = Source::Node {
        id: "previous",
        port: "previous",
    };
    let mut delay = NodeSpec {
        id: "previous",
        module: DelayFactory::MODULE,
        bindings: &[Binding {
            port: "next",
            source: GUARD_OUT,
        }],
        parameters: &[
            Parameter {
                name: "type",
                value: Param::Port(MEAN),
            },
            Parameter {
                name: "initial",
                value: Param::Value(Value::F64(4.0)),
            },
        ],
        trigger: Some("clock"),
    };
    let bindings = [Binding {
        port: "input",
        source: delayed,
    }];
    let exports = [delayed, GUARD_OUT];
    delay.trigger = None;
    let invalid_nodes = [sink(&bindings), delay];
    let invalid = graph(&invalid_nodes, &exports);
    assert_eq!(
        error(&registry, &invalid, BUDGET).path,
        "nodes.previous.delay"
    );

    let nodes = [
        sink(&bindings),
        NodeSpec {
            id: "previous",
            module: DelayFactory::MODULE,
            bindings: &[Binding {
                port: "next",
                source: RING_OUT,
            }],
            parameters: &[
                Parameter {
                    name: "type",
                    value: Param::Port(MEAN),
                },
                Parameter {
                    name: "initial",
                    value: Param::Value(Value::F64(4.0)),
                },
            ],
            trigger: Some("clock"),
        },
        ring(WINDOW3),
    ];
    let mut plan = compile(&registry, &graph(&nodes, &exports), BUDGET).unwrap();
    assert_eq!(plan.snapshot().values, &[Value::F64(4.0), Value::Missing]);
    for sequence in 1..=3 {
        plan.step(context(sequence), &[Value::I64(12)], 1).unwrap();
    }
    for (sequence, previous) in [(4, 4.0), (5, 12.0)] {
        let timer = StepContext {
            trigger: TriggerId(1),
            ..context(sequence)
        };
        assert_eq!(
            plan.step(timer, &[], 1).unwrap().values,
            &[Value::F64(previous); 2]
        );
    }
    // Same-step feedback is now legal because the clocked edge is registered.
    let feedback = [
        sink(&bindings),
        NodeSpec {
            bindings: &[Binding {
                port: "next",
                source: GUARD_OUT,
            }],
            ..nodes[1]
        },
    ];
    let mut feedback = compile(&registry, &graph(&feedback, &exports), BUDGET).unwrap();
    assert_eq!(
        feedback
            .step(
                StepContext {
                    trigger: TriggerId(1),
                    ..context(6)
                },
                &[],
                1
            )
            .unwrap()
            .values,
        &[Value::F64(4.0); 2]
    );
}

#[test]
fn replacement_admission_includes_nested_allocations_and_active_plan() {
    let registry = registry();
    let nodes = [ring(WINDOW3)];
    let spec = graph(&nodes, &[RING_OUT]);
    let mut active = compile(&registry, &spec, BUDGET).unwrap();
    for (sequence, close) in [(1, 9), (2, 12), (3, 15)] {
        active
            .step(context(sequence), &[Value::I64(close)], 1)
            .unwrap();
    }
    let held = active.snapshot();
    let held_context = held.context;
    let held_values = held.values.to_vec();
    let held_events = held.events.to_vec();
    assert_eq!(held_values, [Value::F64(12.0)]);
    let active_hash = active.plan_hash();

    let candidate_nodes = [ring(&[Parameter {
        name: "window",
        value: Param::Int(32),
    }])];
    let candidate = GraphSpec {
        generation: spec.generation + 1,
        ..graph(&candidate_nodes, &[RING_OUT])
    };
    let candidate_bytes = compile(&registry, &candidate, BUDGET)
        .unwrap()
        .allocated_bytes();
    assert_eq!(
        candidate_bytes - active.allocated_bytes(),
        (32 - 3) * size_of::<i64>()
    );
    let mut replay = Vec::with_capacity(8);
    replay.extend([
        (context(4), [Value::I64(18)]),
        (context(5), [Value::I64(21)]),
    ]);
    let replay_buffer_bytes = replay.capacity() * size_of::<(StepContext, [Value; 1])>();
    let retained_snapshot_bytes =
        held_values.capacity() * size_of::<Value>() + held_events.capacity() * size_of::<Event>();
    let required =
        active.allocated_bytes() + candidate_bytes + replay_buffer_bytes + retained_snapshot_bytes;
    let admission = Admission {
        limit_bytes: required - 1,
        active_bytes: active.allocated_bytes(),
        replay_buffer_bytes,
        retained_snapshot_bytes,
    };
    assert_eq!(
        error(&registry, &candidate, admission).kind,
        CompileErrorKind::Budget {
            required,
            limit: required - 1
        }
    );
    assert_eq!(active.plan_hash(), active_hash);
    assert_eq!(active.generation(), spec.generation);
    assert_eq!(
        active.snapshot(),
        Snapshot {
            context: held_context,
            values: &held_values,
            events: &held_events,
        }
    );
    for ((step, inputs), mean) in replay.iter().zip([15.0, 18.0]) {
        let output = active.step(*step, inputs, 1).unwrap();
        assert_eq!(output.context, Some(*step));
        assert_eq!(output.values, &[Value::F64(mean)]);
        assert_eq!(Value::I64(output.events[0].detail), inputs[0]);
    }
    // At the same limit, omitting only the held replay storage would admit it.
    assert!(compile(
        &registry,
        &candidate,
        Admission {
            replay_buffer_bytes: 0,
            ..admission
        }
    )
    .is_ok());
    assert!(compile(
        &registry,
        &candidate,
        Admission {
            limit_bytes: required,
            ..admission
        }
    )
    .is_ok());
    assert_eq!(
        error(
            &registry,
            &candidate,
            Admission {
                active_bytes: usize::MAX,
                ..admission
            }
        )
        .kind,
        CompileErrorKind::SizeOverflow
    );
    let mut underreporting = Registry::new();
    underreporting
        .register(RollingFactory {
            omit_heap_in_contract: true,
            ..RollingFactory::new(1)
        })
        .unwrap();
    assert!(matches!(
        error(&underreporting, &spec, BUDGET).kind,
        CompileErrorKind::FactoryStorage { .. }
    ));
}

#[test]
fn rolling_profile_accounts_reserved_heap_and_reuses_window_scratch_and_batches() {
    let nodes = [ring(WINDOW3)];
    let spec = graph(&nodes, &[RING_OUT]);
    let default_bytes = compile(&registry(), &spec, BUDGET)
        .unwrap()
        .allocated_bytes();
    let make_registry = |scratch_words, spare_values| {
        let mut registry = Registry::new();
        registry
            .register(RollingFactory {
                scratch_words,
                spare_values,
                ..RollingFactory::new(1)
            })
            .unwrap();
        registry
    };
    let scratch_only = make_registry(64, 0);
    let scratch_bytes = compile(&scratch_only, &spec, BUDGET)
        .unwrap()
        .allocated_bytes();
    assert_eq!(scratch_bytes - default_bytes, (64 - 1) * size_of::<u64>());

    // Reserve much more than the three live samples: capacity, not len, is billed.
    let registry = make_registry(64, 1024);
    let bytes = compile(&registry, &spec, BUDGET).unwrap().allocated_bytes();
    assert_eq!(bytes - scratch_bytes, 1024 * size_of::<i64>());
    assert_eq!(
        error(&registry, &spec, Admission::new(bytes - 1)).kind,
        CompileErrorKind::Budget {
            required: bytes,
            limit: bytes - 1,
        }
    );
    let mut plan = compile(&registry, &spec, Admission::new(bytes)).unwrap();
    let output_address = plan.snapshot().values.as_ptr().addr();
    let mut event_addresses = [None; 2];
    for close in 0..96 {
        // Rolling inspects the window allocation and the full zeroed scratch
        // slice on every step, including after each wrap.
        let output = plan
            .step(context(close as u64 + 1), &[Value::I64(close)], 1)
            .unwrap();
        let mean = if close < 2 {
            Value::Missing
        } else {
            Value::F64((close - 1) as f64)
        };
        assert_eq!(output.values, &[mean]);
        assert_eq!(output.values.as_ptr().addr(), output_address);
        assert_eq!(
            output.events,
            &[Event {
                node: NodeId(0),
                code: 10,
                detail: close
            }]
        );
        let address = output.events.as_ptr().addr();
        let previous = event_addresses[(close % 2) as usize].replace(address);
        assert_eq!(previous.unwrap_or(address), address);
    }
    assert_ne!(
        event_addresses[0], event_addresses[1],
        "two staging/publication buffers"
    );
}

#[test]
fn candle_facade_matches_existing_ema_and_retry_does_not_consume() {
    let periods = [4, 1, 2, 4, 260];
    let mut reference = periods.map(|period| Ema::new(period as usize));
    let mut graph = CandlePlan::compile(&periods, BUDGET.limit_bytes).unwrap();
    assert!(CandlePlan::compile(&periods, graph.allocated_bytes() - 1).is_err());
    assert!(CandlePlan::compile(&periods, graph.allocated_bytes()).is_ok());
    assert!(CandlePlan::compile(&[1, 0], BUDGET.limit_bytes)
        .err()
        .unwrap()
        .path
        .ends_with("[1]"));
    assert!(CandlePlan::compile(&[-1], BUDGET.limit_bytes).is_err());
    assert!(CandlePlan::compile(&[i32::MAX], BUDGET.limit_bytes).is_ok());
    assert_eq!(graph.values(), &[None; 5]);
    assert!(graph.push(0, 0).is_err());
    for (index, close) in [i64::MAX, i64::MIN, 8, 8, 8, 12, 14]
        .into_iter()
        .cycle()
        .take(500)
        .enumerate()
    {
        let sequence = 42 + (index as u64) * 2;
        let expected = reference.each_mut().map(|ema| ema.update(close));
        assert_eq!(graph.push(sequence, close).unwrap(), &expected);
        assert!(graph.push(sequence, -123).is_err());
        assert_eq!(graph.values(), &expected);
    }
}
