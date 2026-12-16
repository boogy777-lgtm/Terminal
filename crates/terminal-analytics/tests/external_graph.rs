//! A downstream composition root registers and executes a non-EMA kernel.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use terminal_graph::*;

const COUNT: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
const MODULE: ModuleRef<'static> = ModuleRef {
    id: "analytics.external.accumulator",
    version: 1,
};

struct AccumulatorFactory {
    drops: Arc<AtomicUsize>,
}

impl Factory for AccumulatorFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "downstream-test-v1",
            capabilities: &[],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        if !parameters.is_empty() {
            return Err("no parameters accepted".into());
        }
        Ok(NodeContract {
            inputs: vec![Port {
                name: "in",
                ty: COUNT,
            }],
            outputs: vec![Port {
                name: "out",
                ty: COUNT,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<Accumulator>(),
            scratch_words: 2,
            max_events: 1,
        })
    }

    fn prepare(&self, _: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new_checkpointable(
            Accumulator,
            AccumulatorState {
                sum: 0,
                drops: Arc::clone(&self.drops),
            },
        )
    }
}

struct Accumulator;
struct AccumulatorState {
    sum: i64,
    drops: Arc<AtomicUsize>,
}

impl Drop for AccumulatorState {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl Kernel for Accumulator {
    type State = AccumulatorState;
    type Change = i64;

    fn process(
        &self,
        state: &Self::State,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<Self::Change, KernelFault> {
        self.process_seeded(state, context, RunSeed::default(), io)
    }

    fn process_seeded(
        &self,
        state: &Self::State,
        context: &StepContext,
        seed: RunSeed,
        io: &mut KernelIo<'_>,
    ) -> Result<Self::Change, KernelFault> {
        let Value::I64(value) = io.input(0)? else {
            return Err(KernelFault::Rejected { code: 1, detail: 0 });
        };
        assert_eq!(io.scratch(), &[0, 0]);
        io.scratch()[0] = context.time as u64;
        if value == 13 {
            return Err(KernelFault::Rejected {
                code: 13,
                detail: value,
            });
        }
        let sum = state.sum + value + (seed.value % 11) as i64;
        io.output(0, Value::I64(sum))?;
        io.emit(7, context.time)?;
        if value == -1 {
            // Deliberately ignore the error: the engine must still isolate it.
            let _ = io.emit(8, value);
        }
        Ok(sum)
    }

    fn commit(&self, state: &mut Self::State, change: Self::Change) {
        state.sum = change;
    }

    fn retained_heap_bytes(&self, _: &Self::State) -> Option<usize> {
        // The Arc allocation belongs to the test owner, not to this instance.
        Some(0)
    }
}

impl CheckpointKernel for Accumulator {
    fn checkpoint_size(&self, _: &Self::State) -> usize {
        9
    }

    fn write_checkpoint(
        &self,
        state: &Self::State,
        output: &mut [u8],
    ) -> Result<(), CheckpointFault> {
        if output.len() != 9 {
            return Err(CheckpointFault::Invalid { code: 1 });
        }
        output[0] = 1;
        output[1..].copy_from_slice(&state.sum.to_le_bytes());
        Ok(())
    }

    fn validate_checkpoint(&self, _: &Self::State, input: &[u8]) -> Result<(), CheckpointFault> {
        if input.len() != 9 || input[0] != 1 {
            return Err(CheckpointFault::Invalid { code: 1 });
        }
        Ok(())
    }

    fn restore_checkpoint(&self, state: &mut Self::State, input: &[u8]) {
        state.sum = i64::from_le_bytes(input[1..].try_into().expect("validated state"));
    }
}

fn spec() -> GraphSpec<'static> {
    GraphSpec {
        generation: 1,
        triggers: &[TriggerSpec {
            id: "tick",
            kind: TriggerKind::Quote,
        }],
        inputs: &[InputSpec {
            id: "price",
            trigger: "tick",
            ty: COUNT,
        }],
        nodes: &[NodeSpec {
            id: "acc",
            module: MODULE,
            parameters: &[],
            bindings: &[Binding {
                port: "in",
                source: Source::Input("price"),
            }],
            trigger: None,
        }],
        outputs: &[Source::Node {
            id: "acc",
            port: "out",
        }],
        capabilities: &[],
    }
}

fn context(sequence: u64) -> StepContext {
    StepContext {
        trigger: TriggerId(0),
        sequence,
        journal_record: None,
        time: 100 + sequence as i64,
        revision: 3,
        generation: 1,
        mode: Mode::Replay,
    }
}

fn assert_live_matches_replay(live: Snapshot<'_>, replay: Snapshot<'_>, sequence: u64) {
    let live_context = live.context.unwrap();
    let replay_context = replay.context.unwrap();
    assert_eq!(
        live_context,
        StepContext {
            mode: Mode::Live,
            ..context(sequence)
        }
    );
    assert_eq!(replay_context.mode, Mode::Replay);
    assert_eq!(live.evaluation_id(), replay.evaluation_id());
    assert_eq!(live.values, replay.values);
    assert_eq!(live.events, replay.events);
    assert_eq!(
        StepContext {
            mode: Mode::Replay,
            ..live_context
        },
        replay_context
    );
}

#[test]
fn downstream_registration_atomic_limits_retry_isolation_and_disposal() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    registry
        .register(AccumulatorFactory {
            drops: Arc::clone(&drops),
        })
        .unwrap();
    let mut first = compile(&registry, &spec(), Admission::new(1_000_000)).unwrap();
    let mut independent = compile(&registry, &spec(), Admission::new(1_000_000)).unwrap();

    assert_eq!(first.required_event_capacity(TriggerId(0)), Some(1));
    assert_eq!(first.required_event_capacity(TriggerId(1)), None);
    let committed = first.step(context(1), &[Value::I64(5)], 1).unwrap();
    assert_eq!(committed.values, &[Value::I64(5)]);
    assert_eq!(committed.events[0].detail, 101);
    assert_eq!(committed.context, Some(context(1)));
    assert!(matches!(
        first.step(context(2), &[Value::Bool(true)], 1),
        Err(StepError::InputType { .. })
    ));
    assert!(matches!(
        first.step(context(2), &[Value::I64(1)], 0),
        Err(StepError::Backpressure { .. })
    ));
    assert!(matches!(
        first.step(context(2), &[Value::I64(13)], 1),
        Err(StepError::Kernel {
            fault: KernelFault::Rejected { code: 13, .. },
            ..
        })
    ));
    assert!(matches!(
        first.step(context(2), &[Value::I64(-1)], 1),
        Err(StepError::Kernel {
            fault: KernelFault::OutputOverflow { limit: 1 },
            ..
        })
    ));
    assert_eq!(first.snapshot().values, &[Value::I64(5)]);
    assert_eq!(first.snapshot().events[0].detail, 101);
    assert_eq!(first.snapshot().context, Some(context(1)));

    assert_eq!(
        independent
            .step(context(1), &[Value::I64(9)], 1)
            .unwrap()
            .values,
        &[Value::I64(9)]
    );
    assert_eq!(
        first.step(context(2), &[Value::I64(2)], 1).unwrap().values,
        &[Value::I64(7)]
    );
    assert!(matches!(
        first.step(context(2), &[Value::I64(2)], 1),
        Err(StepError::InvalidSequence { .. })
    ));
    drop(first);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(independent);
    assert_eq!(drops.load(Ordering::SeqCst), 2);
}

#[test]
fn downstream_replay_reconstructs_state_from_controlled_inputs() {
    let mut registry = Registry::new();
    registry
        .register(AccumulatorFactory {
            drops: Arc::default(),
        })
        .unwrap();
    let mut live = compile(&registry, &spec(), Admission::new(1_000_000)).unwrap();
    let mut replay = compile(&registry, &spec(), Admission::new(1_000_000)).unwrap();
    for (sequence, value) in [(1, 3), (2, 8), (3, 5)] {
        let expected = live
            .step(
                StepContext {
                    mode: Mode::Live,
                    ..context(sequence)
                },
                &[Value::I64(value)],
                1,
            )
            .unwrap();
        let actual = replay
            .step(context(sequence), &[Value::I64(value)], 1)
            .unwrap();
        assert_live_matches_replay(expected, actual, sequence);
    }
}

#[test]
fn downstream_compile_resolves_each_input_and_checks_full_port_type_before_prepare() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    registry
        .register(AccumulatorFactory {
            drops: Arc::clone(&drops),
        })
        .unwrap();
    let inputs = [
        InputSpec {
            id: "first",
            trigger: "tick",
            ty: COUNT,
        },
        InputSpec {
            id: "second",
            trigger: "tick",
            ty: PortType {
                unit: Unit::Percent,
                ..COUNT
            },
        },
    ];
    let bindings = [Binding {
        port: "in",
        source: Source::Input("second"),
    }];
    let nodes = [NodeSpec {
        id: "acc",
        module: MODULE,
        parameters: &[],
        bindings: &bindings,
        trigger: None,
    }];
    let mut graph = spec();
    graph.inputs = &inputs;
    graph.nodes = &nodes;
    let error = match compile(&registry, &graph, Admission::new(1_000_000)) {
        Ok(_) => panic!("a mismatched unit must not compile"),
        Err(error) => error,
    };
    assert_eq!(error.path, "nodes.acc.bindings.in");
    assert!(matches!(error.kind, CompileErrorKind::PortMismatch { .. }));
    assert_eq!(drops.load(Ordering::SeqCst), 0);

    let missing = [Binding {
        port: "in",
        source: Source::Input("not-a-series"),
    }];
    let missing_node = [NodeSpec {
        bindings: &missing,
        ..nodes[0]
    }];
    graph.nodes = &missing_node;
    let error = match compile(&registry, &graph, Admission::new(1_000_000)) {
        Ok(_) => panic!("unknown input must not compile"),
        Err(error) => error,
    };
    assert_eq!(error.path, "nodes.acc.bindings.in");
    assert_eq!(error.kind, CompileErrorKind::UnknownBinding);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
}

#[test]
fn downstream_candidate_budget_rejection_leaves_active_plan_running() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    registry
        .register(AccumulatorFactory {
            drops: Arc::clone(&drops),
        })
        .unwrap();
    let mut active = compile(&registry, &spec(), Admission::new(1_000_000)).unwrap();
    let admission = Admission {
        limit_bytes: active.allocated_bytes(),
        active_bytes: active.allocated_bytes(),
        replay_buffer_bytes: 0,
        retained_snapshot_bytes: 0,
    };
    assert!(matches!(
        compile(&registry, &spec(), admission),
        Err(CompileError {
            kind: CompileErrorKind::Budget { .. },
            ..
        })
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(
        active.step(context(1), &[Value::I64(4)], 1).unwrap().values,
        &[Value::I64(4)]
    );
}

fn delayed_spec() -> GraphSpec<'static> {
    GraphSpec {
        nodes: &[
            NodeSpec {
                id: "acc",
                module: MODULE,
                parameters: &[],
                bindings: &[Binding {
                    port: "in",
                    source: Source::Input("price"),
                }],
                trigger: None,
            },
            NodeSpec {
                id: "delay",
                module: DelayFactory::MODULE,
                parameters: &[
                    Parameter {
                        name: "type",
                        value: Param::Port(COUNT),
                    },
                    Parameter {
                        name: "initial",
                        value: Param::Value(Value::I64(0)),
                    },
                ],
                bindings: &[Binding {
                    port: "next",
                    source: Source::Node {
                        id: "acc",
                        port: "out",
                    },
                }],
                trigger: Some("tick"),
            },
        ],
        outputs: &[
            Source::Node {
                id: "acc",
                port: "out",
            },
            Source::Node {
                id: "delay",
                port: "previous",
            },
        ],
        ..spec()
    }
}

fn seeded_registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(AccumulatorFactory {
            drops: Arc::default(),
        })
        .unwrap();
    registry.register(DelayFactory).unwrap();
    registry
}

#[test]
fn checkpoint_restores_seeded_kernel_delay_cursor_slots_and_events() {
    let registry = seeded_registry();
    let mut original = compile(&registry, &delayed_spec(), Admission::new(1_000_000)).unwrap();
    let mut restored = compile(&registry, &delayed_spec(), Admission::new(1_000_000)).unwrap();
    let seed = RunSeed {
        version: 1,
        value: 17,
    };
    original.set_run_seed(seed).unwrap();
    restored.set_run_seed(seed).unwrap();
    assert_eq!(
        original.set_run_seed(RunSeed {
            version: 2,
            value: 0
        }),
        Err(SeedError::UnsupportedVersion(2))
    );
    for (sequence, value) in [(1, 2), (2, 3)] {
        original
            .step(
                StepContext {
                    mode: Mode::Live,
                    ..context(sequence)
                },
                &[Value::I64(value)],
                1,
            )
            .unwrap();
    }
    assert_eq!(original.set_run_seed(seed), Err(SeedError::AlreadyStarted));
    assert!(matches!(
        original.checkpoint(0),
        Err(CheckpointError::Budget { .. })
    ));
    let saved = original.checkpoint(1_000_000).unwrap();
    assert!(saved.allocated_bytes() <= 1_000_000);
    assert!(matches!(
        original.checkpoint(saved.allocated_bytes() - 1),
        Err(CheckpointError::Budget { .. })
    ));
    restored.restore(&saved).unwrap();
    assert_eq!(restored.snapshot(), original.snapshot());
    assert_eq!(restored.snapshot().values, &[Value::I64(17), Value::I64(8)]);
    assert_eq!(restored.set_run_seed(seed), Err(SeedError::AlreadyStarted));
    assert!(matches!(
        restored.step(context(2), &[Value::I64(3)], 1),
        Err(StepError::InvalidSequence { .. })
    ));
    assert!(matches!(
        restored.step(context(3), &[Value::I64(13)], 1),
        Err(StepError::Kernel {
            fault: KernelFault::Rejected { code: 13, .. },
            ..
        })
    ));
    assert_eq!(restored.snapshot(), original.snapshot());
    for (sequence, value, sum, previous) in [(3, 4, 27, 17), (4, 1, 34, 27)] {
        let live = original
            .step(
                StepContext {
                    mode: Mode::Live,
                    ..context(sequence)
                },
                &[Value::I64(value)],
                1,
            )
            .unwrap();
        assert_eq!(live.values, &[Value::I64(sum), Value::I64(previous)]);
        assert_live_matches_replay(
            live,
            restored
                .step(context(sequence), &[Value::I64(value)], 1)
                .unwrap(),
            sequence,
        );
    }
    // Same inputs with a different controlled seed produce a different run.
    let mut other = compile(&registry, &delayed_spec(), Admission::new(1_000_000)).unwrap();
    assert_eq!(other.restore(&saved), Err(CheckpointError::Incompatible));
    assert_ne!(
        other.step(context(1), &[Value::I64(2)], 1).unwrap().values[0],
        Value::I64(8)
    );
}

struct DifferentVersion {
    implementation: u32,
    state: u32,
}
impl Factory for DifferentVersion {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest = AccumulatorFactory {
            drops: Arc::default(),
        }
        .manifest();
        manifest.state_version = self.state;
        manifest.module.version = self.implementation;
        manifest
    }
    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        AccumulatorFactory {
            drops: Arc::default(),
        }
        .describe(parameters)
    }
    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        AccumulatorFactory {
            drops: Arc::default(),
        }
        .prepare(parameters)
    }
}

#[test]
fn checkpoint_rejects_incompatible_generation_versions_and_graph() {
    let registry = seeded_registry();
    let mut source = compile(&registry, &spec(), Admission::new(1_000_000)).unwrap();
    source.step(context(1), &[Value::I64(7)], 1).unwrap();
    let saved = source.checkpoint(1_000_000).unwrap();
    let mut generation_two = spec();
    generation_two.generation = 2;
    let mut target = compile(&registry, &generation_two, Admission::new(1_000_000)).unwrap();
    let before = target.snapshot().values.to_vec();
    assert_eq!(target.restore(&saved), Err(CheckpointError::Incompatible));
    assert_eq!(target.snapshot().values, &before);
    assert_eq!(target.snapshot().context, None);

    let mut changed_registry = Registry::new();
    changed_registry
        .register(DifferentVersion {
            implementation: 1,
            state: 2,
        })
        .unwrap();
    let mut changed = compile(&changed_registry, &spec(), Admission::new(1_000_000)).unwrap();
    changed.step(context(1), &[Value::I64(2)], 1).unwrap();
    assert_eq!(changed.restore(&saved), Err(CheckpointError::Incompatible));
    assert_eq!(
        changed
            .step(context(2), &[Value::I64(1)], 1)
            .unwrap()
            .values,
        &[Value::I64(3)]
    );

    let mut implementation_registry = Registry::new();
    implementation_registry
        .register(DifferentVersion {
            implementation: 2,
            state: 1,
        })
        .unwrap();
    let original_node = &spec().nodes[0];
    let version_two_node = [NodeSpec {
        module: ModuleRef {
            version: 2,
            ..MODULE
        },
        ..*original_node
    }];
    let mut version_two_graph = spec();
    version_two_graph.nodes = &version_two_node;
    let mut implementation = compile(
        &implementation_registry,
        &version_two_graph,
        Admission::new(1_000_000),
    )
    .unwrap();
    assert_eq!(
        implementation.restore(&saved),
        Err(CheckpointError::Incompatible)
    );

    let mut different_outputs = spec();
    different_outputs.outputs = &[Source::Input("price")];
    let mut graph = compile(&registry, &different_outputs, Admission::new(1_000_000)).unwrap();
    assert_eq!(graph.restore(&saved), Err(CheckpointError::Incompatible));
}

fn two_node_spec() -> GraphSpec<'static> {
    GraphSpec {
        nodes: &[
            NodeSpec {
                id: "acc",
                module: MODULE,
                parameters: &[],
                bindings: &[Binding {
                    port: "in",
                    source: Source::Input("price"),
                }],
                trigger: None,
            },
            NodeSpec {
                id: "second",
                module: MODULE,
                parameters: &[],
                bindings: &[Binding {
                    port: "in",
                    source: Source::Node {
                        id: "acc",
                        port: "out",
                    },
                }],
                trigger: None,
            },
        ],
        outputs: &[Source::Node {
            id: "second",
            port: "out",
        }],
        ..spec()
    }
}

#[test]
fn invalid_later_kernel_checkpoint_does_not_restore_earlier_kernel() {
    let registry = seeded_registry();
    let mut source = compile(&registry, &two_node_spec(), Admission::new(1_000_000)).unwrap();
    source.step(context(1), &[Value::I64(5)], 2).unwrap();
    let mut checkpoint = source.checkpoint(1_000_000).unwrap();
    checkpoint.node_state_mut(NodeId(1)).unwrap()[0] = 99;

    let mut target = compile(&registry, &two_node_spec(), Admission::new(1_000_000)).unwrap();
    let mut control = compile(&registry, &two_node_spec(), Admission::new(1_000_000)).unwrap();
    target.step(context(1), &[Value::I64(2)], 2).unwrap();
    control.step(context(1), &[Value::I64(2)], 2).unwrap();
    assert_eq!(
        target.restore(&checkpoint),
        Err(CheckpointError::Kernel {
            node: NodeId(1),
            fault: CheckpointFault::Invalid { code: 1 },
        })
    );
    assert_eq!(target.snapshot(), control.snapshot());
    assert_eq!(
        target.step(context(2), &[Value::I64(1)], 2).unwrap(),
        control.step(context(2), &[Value::I64(1)], 2).unwrap()
    );
}
