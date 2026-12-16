use std::panic::{catch_unwind, AssertUnwindSafe};
use terminal_graph::*;

const TY: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
const MODULE: ModuleRef<'static> = ModuleRef {
    id: "test.fault",
    version: 1,
};
const BUDGET: Admission = Admission::new(1024 * 1024);

struct TestFactory;
struct TestKernel {
    failing: bool,
}

struct VariantFactory {
    build: &'static str,
    state_version: u32,
    warmup: usize,
}

impl Factory for VariantFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            build: self.build,
            state_version: self.state_version,
            ..TestFactory.manifest()
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        let mut contract = TestFactory.describe(parameters)?;
        contract.warmup_events = self.warmup;
        Ok(contract)
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        TestFactory.prepare(parameters)
    }
}

impl Factory for TestFactory {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "fault-fixture-v1",
            capabilities: &[],
        }
    }

    fn describe(&self, _: &[Parameter<'_>]) -> Result<NodeContract, String> {
        Ok(NodeContract {
            inputs: vec![Port { name: "in", ty: TY }],
            outputs: vec![Port {
                name: "out",
                ty: TY,
            }],
            timing: Timing::Instant,
            warmup_events: 2,
            storage_bytes: PreparedKernel::inline_storage_bytes::<TestKernel>(),
            scratch_words: 0,
            max_events: 1,
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        let failing = matches!(
            parameters,
            [Parameter {
                name: "fail",
                value: Param::Int(1)
            }]
        );
        PreparedKernel::new_checkpointable(TestKernel { failing }, 0)
    }
}

impl Kernel for TestKernel {
    type State = u64;
    type Change = u64;

    fn process(
        &self,
        state: &u64,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<u64, KernelFault> {
        let Value::I64(value) = io.input(0)? else {
            return Err(KernelFault::InputIndex(0));
        };
        io.output(0, Value::I64(value + *state as i64 + 1))?;
        io.emit(
            1,
            context.sequence as i64 * 1_000 + context.revision as i64 * 100 + context.time,
        )?;
        if self.failing && context.revision == 7 {
            return Err(KernelFault::Rejected { code: 7, detail: 0 });
        }
        if self.failing && context.revision == 8 {
            panic!("trusted process failure");
        }
        Ok(*state + 1)
    }

    fn commit(&self, state: &mut u64, change: u64) {
        *state = change;
    }

    fn retained_heap_bytes(&self, _: &u64) -> Option<usize> {
        Some(0)
    }
}

impl CheckpointKernel for TestKernel {
    fn checkpoint_size(&self, _: &u64) -> usize {
        8
    }

    fn write_checkpoint(&self, state: &u64, output: &mut [u8]) -> Result<(), CheckpointFault> {
        output.copy_from_slice(&state.to_le_bytes());
        Ok(())
    }

    fn validate_checkpoint(&self, _: &u64, input: &[u8]) -> Result<(), CheckpointFault> {
        if input.len() == 8 {
            Ok(())
        } else {
            Err(CheckpointFault::Invalid { code: 1 })
        }
    }

    fn restore_checkpoint(&self, state: &mut u64, input: &[u8]) {
        *state = u64::from_le_bytes(input.try_into().unwrap());
    }
}

fn context(sequence: u64, revision: u64) -> StepContext {
    StepContext {
        trigger: TriggerId(0),
        sequence,
        journal_record: None,
        time: sequence as i64 * 10,
        revision,
        generation: 1,
        mode: Mode::Live,
    }
}

fn saved_bytes(plan: &Plan) -> Vec<Vec<u8>> {
    let mut checkpoint = plan.checkpoint(usize::MAX).unwrap();
    (0..5)
        .map(|index| checkpoint.node_state_mut(NodeId(index)).unwrap().to_vec())
        .collect()
}

#[test]
fn failed_stage_marks_transitive_dependants_and_preserves_checkpoint() {
    let mut registry = Registry::new();
    registry.register(TestFactory).unwrap();
    let triggers = [TriggerSpec {
        id: "bar",
        kind: TriggerKind::BarClose,
    }];
    let inputs = [InputSpec {
        id: "price",
        trigger: "bar",
        ty: TY,
    }];
    let from = |id| {
        [Binding {
            port: "in",
            source: Source::Node { id, port: "out" },
        }]
    };
    let from_source = [Binding {
        port: "in",
        source: Source::Input("price"),
    }];
    let from_upstream = from("upstream");
    let from_fault = from("fault");
    let from_child = from("child");
    let fail = [Parameter {
        name: "fail",
        value: Param::Int(1),
    }];
    let nodes = [
        NodeSpec {
            id: "grandchild",
            module: MODULE,
            parameters: &[],
            bindings: &from_child,
            trigger: None,
        },
        NodeSpec {
            id: "child",
            module: MODULE,
            parameters: &[],
            bindings: &from_fault,
            trigger: None,
        },
        NodeSpec {
            id: "fault",
            module: MODULE,
            parameters: &fail,
            bindings: &from_upstream,
            trigger: None,
        },
        NodeSpec {
            id: "sibling",
            module: MODULE,
            parameters: &[],
            bindings: &from_source,
            trigger: None,
        },
        NodeSpec {
            id: "upstream",
            module: MODULE,
            parameters: &[],
            bindings: &from_source,
            trigger: None,
        },
    ];
    let outputs = [
        Source::Node {
            id: "grandchild",
            port: "out",
        },
        Source::Node {
            id: "sibling",
            port: "out",
        },
    ];
    let spec = GraphSpec {
        generation: 1,
        triggers: &triggers,
        inputs: &inputs,
        nodes: &nodes,
        outputs: &outputs,
        capabilities: &[],
    };
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    let mut independent = compile(&registry, &spec, BUDGET).unwrap();
    plan.step(context(1, 0), &[Value::I64(10)], 5).unwrap();
    let before_values = plan.snapshot().values.to_vec();
    let before_events = plan.snapshot().events.to_vec();
    let before_bytes = saved_bytes(&plan);
    let fault = KernelFault::Rejected { code: 7, detail: 0 };
    let failed = context(2, 7);
    assert_eq!(
        plan.step(failed, &[Value::I64(20)], 5),
        Err(StepError::Kernel {
            node: NodeId(2),
            fault
        })
    );
    assert_eq!(plan.snapshot().context, Some(context(1, 0)));
    assert_eq!(plan.snapshot().values, before_values);
    assert_eq!(plan.snapshot().events, before_events);
    assert_eq!(saved_bytes(&plan), before_bytes);
    assert_eq!(
        plan.node_diagnostic(NodeId(2)),
        Some(NodeDiagnostic::Failed {
            context: failed,
            fault: NodeFault::Kernel(fault)
        })
    );
    for node in [NodeId(0), NodeId(1)] {
        assert_eq!(
            plan.node_diagnostic(node),
            Some(NodeDiagnostic::Dependent {
                node: NodeId(2),
                context: failed,
                fault: NodeFault::Kernel(fault)
            })
        );
    }
    for node in [NodeId(3), NodeId(4)] {
        assert_eq!(plan.node_diagnostic(node), Some(NodeDiagnostic::Healthy));
    }
    assert_eq!(plan.node_diagnostic(NodeId(5)), None);
    assert!(independent.step(context(1, 0), &[Value::I64(3)], 5).is_ok());
    assert!(independent.step(context(2, 0), &[Value::I64(3)], 5).is_ok());
    assert_eq!(
        independent.node_diagnostic(NodeId(2)),
        Some(NodeDiagnostic::Healthy)
    );
    plan.step(context(2, 0), &[Value::I64(20)], 5).unwrap();
    for node in 0..5 {
        assert_eq!(
            plan.node_diagnostic(NodeId(node)),
            Some(NodeDiagnostic::Healthy)
        );
    }
    assert_eq!(saved_bytes(&plan), vec![2_u64.to_le_bytes().to_vec(); 5]);

    let before_values = plan.snapshot().values.to_vec();
    let before_events = plan.snapshot().events.to_vec();
    let before_bytes = saved_bytes(&plan);
    let before_checkpoint = plan.checkpoint(usize::MAX).unwrap();
    let panic_context = context(3, 8);
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let _ = plan.step(panic_context, &[Value::I64(30)], 5);
    }))
    .expect_err("original unwind reaches caller");
    assert_eq!(
        caught.downcast_ref::<&str>(),
        Some(&"trusted process failure")
    );
    assert_eq!(plan.snapshot().values, before_values);
    assert_eq!(plan.snapshot().events, before_events);
    assert_eq!(saved_bytes(&plan), before_bytes);
    assert_eq!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Dependent {
            node: NodeId(2),
            context: panic_context,
            fault: NodeFault::Unwind
        })
    );
    assert!(independent.step(context(3, 0), &[Value::I64(3)], 5).is_ok());
    plan.restore(&before_checkpoint).unwrap();
    assert_eq!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Healthy)
    );
    plan.step(context(3, 0), &[Value::I64(30)], 5).unwrap();
    assert_eq!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Healthy)
    );
    assert_eq!(saved_bytes(&plan), vec![3_u64.to_le_bytes().to_vec(); 5]);
}

#[test]
fn independent_trigger_faults_coexist_and_clear_only_when_their_node_runs() {
    let mut registry = Registry::new();
    registry.register(TestFactory).unwrap();
    let triggers = [
        TriggerSpec {
            id: "a",
            kind: TriggerKind::BarClose,
        },
        TriggerSpec {
            id: "b",
            kind: TriggerKind::Timer,
        },
    ];
    let inputs = [
        InputSpec {
            id: "x",
            trigger: "a",
            ty: TY,
        },
        InputSpec {
            id: "y",
            trigger: "b",
            ty: TY,
        },
    ];
    let first = [Binding {
        port: "in",
        source: Source::Input("x"),
    }];
    let second = [Binding {
        port: "in",
        source: Source::Input("y"),
    }];
    let fail = [Parameter {
        name: "fail",
        value: Param::Int(1),
    }];
    let nodes = [
        NodeSpec {
            id: "first",
            module: MODULE,
            parameters: &fail,
            bindings: &first,
            trigger: None,
        },
        NodeSpec {
            id: "second",
            module: MODULE,
            parameters: &fail,
            bindings: &second,
            trigger: None,
        },
    ];
    let spec = GraphSpec {
        generation: 1,
        triggers: &triggers,
        inputs: &inputs,
        nodes: &nodes,
        outputs: &[],
        capabilities: &[],
    };
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    let second_context = |revision, sequence| StepContext {
        trigger: TriggerId(1),
        ..context(sequence, revision)
    };
    assert!(matches!(
        plan.step(context(1, 7), &[Value::I64(1)], 1),
        Err(StepError::Kernel {
            node: NodeId(0),
            ..
        })
    ));
    assert!(matches!(
        plan.step(second_context(7, 1), &[Value::I64(1)], 1),
        Err(StepError::Kernel {
            node: NodeId(1),
            ..
        })
    ));
    assert!(matches!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Failed { .. })
    ));
    assert!(matches!(
        plan.node_diagnostic(NodeId(1)),
        Some(NodeDiagnostic::Failed { .. })
    ));
    plan.step(second_context(0, 1), &[Value::I64(1)], 1)
        .unwrap();
    assert!(matches!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Failed { .. })
    ));
    assert_eq!(
        plan.node_diagnostic(NodeId(1)),
        Some(NodeDiagnostic::Healthy)
    );
    plan.step(context(2, 0), &[Value::I64(1)], 1).unwrap();
    assert_eq!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Healthy)
    );
}

#[test]
fn checkpoint_requires_exact_definition_and_generation_not_only_module_name() {
    let mut registry = Registry::new();
    registry.register(TestFactory).unwrap();
    let triggers = [TriggerSpec {
        id: "bar",
        kind: TriggerKind::BarClose,
    }];
    let other_trigger = [TriggerSpec {
        kind: TriggerKind::Quote,
        ..triggers[0]
    }];
    let inputs = [
        InputSpec {
            id: "first",
            trigger: "bar",
            ty: TY,
        },
        InputSpec {
            id: "second",
            trigger: "bar",
            ty: TY,
        },
    ];
    let first = [Binding {
        port: "in",
        source: Source::Input("first"),
    }];
    let second = [Binding {
        port: "in",
        source: Source::Input("second"),
    }];
    let params = [Parameter {
        name: "fail",
        value: Param::Int(1),
    }];
    let node = |bindings, parameters| NodeSpec {
        id: "one",
        module: MODULE,
        parameters,
        bindings,
        trigger: None,
    };
    let base_nodes = [node(&first, &[])];
    let other_source = [node(&second, &[])];
    let other_parameter = [node(&first, &params)];
    let make_spec = |generation, triggers, nodes| GraphSpec {
        generation,
        triggers,
        inputs: &inputs,
        nodes,
        outputs: &[],
        capabilities: &[],
    };
    let baseline = make_spec(1, &triggers, &base_nodes);
    let mut plan = compile(&registry, &baseline, BUDGET).unwrap();
    assert_eq!(plan.node_warmup(NodeId(0)), Some(2));
    plan.step(context(1, 0), &[Value::I64(4), Value::I64(4)], 1)
        .unwrap();
    let checkpoint = plan.checkpoint(usize::MAX).unwrap();
    let mut matching = compile(&registry, &baseline, BUDGET).unwrap();
    matching.restore(&checkpoint).unwrap();
    for spec in [
        make_spec(1, &triggers, &other_source),
        make_spec(1, &triggers, &other_parameter),
        make_spec(1, &other_trigger, &base_nodes),
        make_spec(2, &triggers, &base_nodes),
    ] {
        let mut candidate = compile(&registry, &spec, BUDGET).unwrap();
        assert_eq!(
            candidate.restore(&checkpoint),
            Err(CheckpointError::Incompatible)
        );
        assert_eq!(candidate.snapshot().context, None);
    }
    for factory in [
        VariantFactory {
            build: "other-build",
            state_version: 1,
            warmup: 2,
        },
        VariantFactory {
            build: "fault-fixture-v1",
            state_version: 2,
            warmup: 2,
        },
        VariantFactory {
            build: "fault-fixture-v1",
            state_version: 1,
            warmup: 3,
        },
    ] {
        let mut registry = Registry::new();
        registry.register(factory).unwrap();
        let mut candidate = compile(&registry, &baseline, BUDGET).unwrap();
        assert_eq!(
            candidate.restore(&checkpoint),
            Err(CheckpointError::Incompatible)
        );
    }
}

#[test]
fn equal_inputs_still_advance_state_and_propagate_sequence_time_revision() {
    let mut registry = Registry::new();
    registry.register(TestFactory).unwrap();
    let triggers = [TriggerSpec {
        id: "bar",
        kind: TriggerKind::BarClose,
    }];
    let inputs = [InputSpec {
        id: "price",
        trigger: "bar",
        ty: TY,
    }];
    let bindings = [Binding {
        port: "in",
        source: Source::Input("price"),
    }];
    let nodes = [NodeSpec {
        id: "one",
        module: MODULE,
        parameters: &[],
        bindings: &bindings,
        trigger: None,
    }];
    let outputs = [Source::Node {
        id: "one",
        port: "out",
    }];
    let spec = GraphSpec {
        generation: 1,
        triggers: &triggers,
        inputs: &inputs,
        nodes: &nodes,
        outputs: &outputs,
        capabilities: &[],
    };
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    for (sequence, time, revision) in [(1, 5, 0), (2, 5, 0), (3, 10, 0), (4, 10, 3)] {
        let context = StepContext {
            time,
            ..context(sequence, revision)
        };
        let snapshot = plan.step(context, &[Value::I64(10)], 1).unwrap();
        assert_eq!(snapshot.values, &[Value::I64(10 + sequence as i64)]);
        assert_eq!(snapshot.context, Some(context));
        assert_eq!(
            snapshot.events[0].detail,
            sequence as i64 * 1_000 + revision as i64 * 100 + time
        );
    }
}

#[test]
fn dependency_diagnostics_follow_delay_feedback_and_terminate() {
    let mut registry = Registry::new();
    registry.register(TestFactory).unwrap();
    registry.register(DelayFactory).unwrap();
    let triggers = [TriggerSpec {
        id: "clock",
        kind: TriggerKind::Timer,
    }];
    let delay_parameters = [
        Parameter {
            name: "type",
            value: Param::Port(TY),
        },
        Parameter {
            name: "initial",
            value: Param::Value(Value::I64(0)),
        },
    ];
    let fail = [Parameter {
        name: "fail",
        value: Param::Int(1),
    }];
    let feedback = [Binding {
        port: "next",
        source: Source::Node {
            id: "fault",
            port: "out",
        },
    }];
    let delayed = [Binding {
        port: "in",
        source: Source::Node {
            id: "delay",
            port: "previous",
        },
    }];
    let nodes = [
        NodeSpec {
            id: "delay",
            module: DelayFactory::MODULE,
            parameters: &delay_parameters,
            bindings: &feedback,
            trigger: Some("clock"),
        },
        NodeSpec {
            id: "fault",
            module: MODULE,
            parameters: &fail,
            bindings: &delayed,
            trigger: None,
        },
    ];
    let spec = GraphSpec {
        generation: 1,
        triggers: &triggers,
        inputs: &[],
        nodes: &nodes,
        outputs: &[],
        capabilities: &[],
    };
    let mut plan = compile(&registry, &spec, BUDGET).unwrap();
    let failed = context(1, 7);
    assert!(matches!(
        plan.step(failed, &[], 1),
        Err(StepError::Kernel {
            node: NodeId(1),
            ..
        })
    ));
    assert_eq!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Dependent {
            node: NodeId(1),
            context: failed,
            fault: NodeFault::Kernel(KernelFault::Rejected { code: 7, detail: 0 })
        })
    );
    plan.step(context(1, 0), &[], 1).unwrap();
    assert_eq!(
        plan.node_diagnostic(NodeId(0)),
        Some(NodeDiagnostic::Healthy)
    );
}
