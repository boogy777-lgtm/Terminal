use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use terminal_domain::identity::{
    Adjustment, Channel, Label, PriceUnit, QuantityUnit, Resolution, SeriesId, SeriesSource,
    Versioned,
};
use terminal_graph::{region::*, *};

const TY: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
const MODULE: ModuleRef<'static> = ModuleRef {
    id: "installed.warm",
    version: 1,
};
const PERIOD1: &[Parameter<'static>] = &[Parameter {
    name: "period",
    value: Param::Int(1),
}];
const PERIOD2: &[Parameter<'static>] = &[Parameter {
    name: "period",
    value: Param::Int(2),
}];
const PERIOD3: &[Parameter<'static>] = &[Parameter {
    name: "period",
    value: Param::Int(3),
}];
const TRIGGERS: &[TriggerSpec<'static>] = &[
    TriggerSpec {
        id: "a",
        kind: TriggerKind::Quote,
    },
    TriggerSpec {
        id: "b",
        kind: TriggerKind::Quote,
    },
    TriggerSpec {
        id: "c",
        kind: TriggerKind::Quote,
    },
];
const INPUTS: &[InputSpec<'static>] = &[
    InputSpec {
        id: "a",
        trigger: "a",
        ty: TY,
    },
    InputSpec {
        id: "b",
        trigger: "b",
        ty: TY,
    },
    InputSpec {
        id: "c",
        trigger: "c",
        ty: TY,
    },
];
const FIRST_BINDINGS: &[Binding<'static>] = &[Binding {
    port: "in",
    source: Source::Input("in"),
}];
const SECOND_BINDINGS: &[Binding<'static>] = &[Binding {
    port: "in",
    source: Source::Node {
        id: "private",
        port: "out",
    },
}];
const NODES: &[NodeSpec<'static>] = &[
    NodeSpec {
        id: "private",
        module: MODULE,
        parameters: PERIOD2,
        bindings: FIRST_BINDINGS,
        trigger: None,
    },
    NodeSpec {
        id: "published",
        module: MODULE,
        parameters: PERIOD1,
        bindings: SECOND_BINDINGS,
        trigger: None,
    },
];
const EXPORTS: &[Export<'static>] = &[Export {
    name: "result",
    node: "published",
    port: "out",
}];
const REGION: Region<'static> = Region {
    inputs: &["in"],
    nodes: NODES,
    outputs: EXPORTS,
};

struct Installed(Arc<AtomicUsize>);

impl Factory for Installed {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: MODULE,
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "regions.test",
            capabilities: &[],
        }
    }

    fn describe(&self, params: &[Parameter<'_>]) -> Result<NodeContract, String> {
        period(params)?;
        Ok(NodeContract {
            inputs: vec![Port { name: "in", ty: TY }],
            outputs: vec![Port {
                name: "out",
                ty: TY,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<Warm>(),
            scratch_words: 0,
            max_events: 0,
        })
    }

    fn prepare(&self, params: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        PreparedKernel::new_checkpointable(Warm(period(params)?), 0)
    }
}

fn period(params: &[Parameter<'_>]) -> Result<usize, String> {
    match params {
        [Parameter {
            name: "period",
            value: Param::Int(n @ 1..=100),
        }] => Ok(*n as usize),
        _ => Err("invalid period".into()),
    }
}

struct Warm(usize);
impl Kernel for Warm {
    type State = usize;
    type Change = usize;

    fn process(
        &self,
        state: &usize,
        _: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<usize, KernelFault> {
        let value = io.input(0)?;
        let count = *state + usize::from(value != Value::Missing);
        io.output(
            0,
            if count >= self.0 {
                value
            } else {
                Value::Missing
            },
        )?;
        Ok(count)
    }
    fn commit(&self, state: &mut usize, next: usize) {
        *state = next;
    }
    fn retained_heap_bytes(&self, _: &usize) -> Option<usize> {
        Some(0)
    }
}

impl CheckpointKernel for Warm {
    fn checkpoint_size(&self, _: &usize) -> usize {
        std::mem::size_of::<usize>()
    }

    fn write_checkpoint(&self, state: &usize, output: &mut [u8]) -> Result<(), CheckpointFault> {
        output.copy_from_slice(&state.to_le_bytes());
        Ok(())
    }

    fn validate_checkpoint(&self, _: &usize, input: &[u8]) -> Result<(), CheckpointFault> {
        if input.len() == std::mem::size_of::<usize>() {
            Ok(())
        } else {
            Err(CheckpointFault::Invalid { code: 1 })
        }
    }

    fn restore_checkpoint(&self, state: &mut usize, input: &[u8]) {
        *state = usize::from_le_bytes(input.try_into().unwrap());
    }
}

fn registry() -> (Registry, Arc<AtomicUsize>) {
    let prepares = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    registry.register(Installed(prepares.clone())).unwrap();
    (registry, prepares)
}

fn context(sequence: u64, trigger: usize) -> StepContext {
    StepContext {
        trigger: TriggerId(trigger),
        sequence,
        journal_record: None,
        time: sequence as i64,
        revision: 1,
        generation: 1,
        mode: Mode::Live,
    }
}

fn build(registry: &Registry, graph: &RegionGraph<'_>) -> Result<Plan, CompileError> {
    compile_regions(registry, graph, Admission::new(1_000_000), 1_000_000)
}

#[test]
fn independent_instances_inputs_periods_and_snapshots() {
    let (registry, prepares) = registry();
    let a = [RegionBinding {
        input: "in",
        source: RegionSource::Input("a"),
    }];
    let b = [RegionBinding {
        input: "in",
        source: RegionSource::Input("b"),
    }];
    let b_period = [NodeParameters {
        node: "private",
        parameters: PERIOD3,
    }];
    let instances = [
        Instance {
            id: "one",
            region: &REGION,
            bindings: &a,
            parameters: &[],
        },
        Instance {
            id: "two",
            region: &REGION,
            bindings: &b,
            parameters: &b_period,
        },
    ];
    let graph = RegionGraph {
        generation: 1,
        triggers: TRIGGERS,
        inputs: INPUTS,
        instances: &instances,
        outputs: &[],
        capabilities: &[],
    };
    let mut plan = build(&registry, &graph).unwrap();
    assert_eq!(prepares.load(Ordering::SeqCst), 4);
    assert_eq!(
        plan.step(context(1, 0), &[Value::I64(10)], 0)
            .unwrap()
            .values,
        &[Value::Missing, Value::Missing]
    );
    assert_eq!(
        plan.step(context(2, 1), &[Value::I64(20)], 0)
            .unwrap()
            .values,
        &[Value::Missing, Value::Missing]
    );
    assert_eq!(
        plan.step(context(3, 0), &[Value::I64(11)], 0)
            .unwrap()
            .values,
        &[Value::I64(11), Value::Missing]
    );
    assert_eq!(
        plan.step(context(4, 1), &[Value::I64(21)], 0)
            .unwrap()
            .values,
        &[Value::I64(11), Value::Missing]
    );
    assert_eq!(
        plan.step(context(5, 1), &[Value::I64(22)], 0)
            .unwrap()
            .values,
        &[Value::I64(11), Value::I64(22)]
    );
    assert_eq!(plan.snapshot().context, Some(context(5, 1)));

    let c = [RegionBinding {
        input: "in",
        source: RegionSource::Input("c"),
    }];
    let a_period = [NodeParameters {
        node: "private",
        parameters: PERIOD1,
    }];
    let changed = [
        Instance {
            id: "one",
            region: &REGION,
            bindings: &c,
            parameters: &a_period,
        },
        Instance {
            id: "two",
            region: &REGION,
            bindings: &b,
            parameters: &b_period,
        },
    ];
    let changed_graph = RegionGraph {
        instances: &changed,
        ..graph
    };
    let mut changed_plan = build(&registry, &changed_graph).unwrap();
    assert_eq!(
        changed_plan
            .step(context(1, 2), &[Value::I64(42)], 0)
            .unwrap()
            .values,
        &[Value::I64(42), Value::Missing]
    );
    for sequence in 2..=3 {
        assert_eq!(
            changed_plan
                .step(context(sequence, 1), &[Value::I64(30)], 0)
                .unwrap()
                .values,
            &[Value::I64(42), Value::Missing]
        );
    }
    assert_eq!(
        changed_plan
            .step(context(4, 1), &[Value::I64(31)], 0)
            .unwrap()
            .values,
        &[Value::I64(42), Value::I64(31)]
    );
    assert_eq!(plan.snapshot().values, &[Value::I64(11), Value::I64(22)]);
}

#[test]
fn declared_cross_region_link_and_compiler_cycle() {
    let (registry, _) = registry();
    let a = [RegionBinding {
        input: "in",
        source: RegionSource::Input("a"),
    }];
    let b = [RegionBinding {
        input: "in",
        source: RegionSource::Output {
            instance: "one",
            port: "result",
        },
    }];
    let instances = [
        Instance {
            id: "one",
            region: &REGION,
            bindings: &a,
            parameters: &[],
        },
        Instance {
            id: "two",
            region: &REGION,
            bindings: &b,
            parameters: &[],
        },
    ];
    let output = [RegionSource::Output {
        instance: "two",
        port: "result",
    }];
    let graph = RegionGraph {
        generation: 1,
        triggers: TRIGGERS,
        inputs: INPUTS,
        instances: &instances,
        outputs: &output,
        capabilities: &[],
    };
    let mut plan = build(&registry, &graph).unwrap();
    assert_eq!(
        plan.step(context(1, 0), &[Value::I64(1)], 0)
            .unwrap()
            .values,
        &[Value::Missing, Value::Missing, Value::Missing]
    );
    assert_eq!(
        plan.step(context(2, 0), &[Value::I64(2)], 0)
            .unwrap()
            .values,
        &[Value::Missing, Value::I64(2), Value::Missing]
    );
    assert_eq!(
        plan.step(context(3, 0), &[Value::I64(3)], 0)
            .unwrap()
            .values,
        &[Value::I64(3), Value::I64(3), Value::I64(3)]
    );
    let before = plan.snapshot().values.to_vec();
    let cycle_a = [RegionBinding {
        input: "in",
        source: RegionSource::Output {
            instance: "two",
            port: "result",
        },
    }];
    let cycle = [
        Instance {
            id: "one",
            region: &REGION,
            bindings: &cycle_a,
            parameters: &[],
        },
        Instance {
            id: "two",
            region: &REGION,
            bindings: &b,
            parameters: &[],
        },
    ];
    let err = match build(
        &registry,
        &RegionGraph {
            instances: &cycle,
            ..graph
        },
    ) {
        Err(err) => err,
        Ok(_) => panic!("cycle accepted"),
    };
    assert_eq!(err.kind, CompileErrorKind::InstantCycle);
    assert_eq!(plan.snapshot().values, before);
}

#[test]
fn invalid_bindings_collisions_and_budget_fail_before_preparation() {
    let (registry, prepares) = registry();
    let input = [RegionBinding {
        input: "in",
        source: RegionSource::Input("a"),
    }];
    let private = [RegionBinding {
        input: "in",
        source: RegionSource::Output {
            instance: "one",
            port: "private",
        },
    }];
    let unknown = [RegionBinding {
        input: "wrong",
        source: RegionSource::Input("a"),
    }];
    let instance = |id, bindings| Instance {
        id,
        region: &REGION,
        bindings,
        parameters: &[],
    };
    let valid = [instance("one", &input)];
    let graph = RegionGraph {
        generation: 1,
        triggers: TRIGGERS,
        inputs: INPUTS,
        instances: &valid,
        outputs: &[],
        capabilities: &[],
    };
    let kind = |graph: &RegionGraph<'_>| match build(&registry, graph) {
        Ok(_) => panic!("invalid graph accepted"),
        Err(err) => err.kind,
    };
    let collision = [instance("same", &input), instance("same", &input)];
    assert_eq!(
        kind(&RegionGraph {
            instances: &collision,
            ..graph
        }),
        CompileErrorKind::DuplicateId
    );
    let illegal = [instance("one", &input), instance("two", &private)];
    assert_eq!(
        kind(&RegionGraph {
            instances: &illegal,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let wrong = [instance("one", &unknown)];
    assert_eq!(
        kind(&RegionGraph {
            instances: &wrong,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let missing = [instance("one", &[])];
    assert_eq!(
        kind(&RegionGraph {
            instances: &missing,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let duplicate = [
        RegionBinding {
            input: "in",
            source: RegionSource::Input("a"),
        },
        RegionBinding {
            input: "in",
            source: RegionSource::Input("a"),
        },
    ];
    let duplicated_binding = [instance("one", &duplicate)];
    assert_eq!(
        kind(&RegionGraph {
            instances: &duplicated_binding,
            ..graph
        }),
        CompileErrorKind::DuplicateId
    );
    let unknown_source = [RegionBinding {
        input: "in",
        source: RegionSource::Input("absent"),
    }];
    let wrong_source = [instance("one", &unknown_source)];
    assert_eq!(
        kind(&RegionGraph {
            instances: &wrong_source,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let extra_input_region = Region {
        inputs: &["in", "unused"],
        ..REGION
    };
    let unused_invalid = [
        RegionBinding {
            input: "in",
            source: RegionSource::Input("a"),
        },
        RegionBinding {
            input: "unused",
            source: RegionSource::Input("absent"),
        },
    ];
    let unused_instance = [Instance {
        id: "one",
        region: &extra_input_region,
        bindings: &unused_invalid,
        parameters: &[],
    }];
    assert_eq!(
        kind(&RegionGraph {
            instances: &unused_instance,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let unknown_output = [RegionSource::Output {
        instance: "one",
        port: "private",
    }];
    assert_eq!(
        kind(&RegionGraph {
            outputs: &unknown_output,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let bad_exports = [Export {
        name: "result",
        node: "published",
        port: "not-an-output",
    }];
    let bad_region = Region {
        outputs: &bad_exports,
        ..REGION
    };
    let bad_export_instance = [Instance {
        id: "one",
        region: &bad_region,
        bindings: &input,
        parameters: &[],
    }];
    assert_eq!(
        kind(&RegionGraph {
            instances: &bad_export_instance,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let bad_parameters = [NodeParameters {
        node: "private-but-not-a-node",
        parameters: PERIOD1,
    }];
    let bad_parameters_instance = [Instance {
        id: "one",
        region: &REGION,
        bindings: &input,
        parameters: &bad_parameters,
    }];
    assert_eq!(
        kind(&RegionGraph {
            instances: &bad_parameters_instance,
            ..graph
        }),
        CompileErrorKind::UnknownBinding
    );
    let err = match compile_regions(&registry, &graph, Admission::new(1_000_000), 0) {
        Ok(_) => panic!("unbounded expansion"),
        Err(err) => err,
    };
    assert!(matches!(
        err.kind,
        CompileErrorKind::Budget { limit: 0, .. }
    ));
    assert_eq!(prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn mismatched_input_type_and_local_collisions_are_rejected() {
    let (registry, prepares) = registry();
    let bool_inputs = [InputSpec {
        id: "boolean",
        trigger: "a",
        ty: PortType {
            scalar: Scalar::Bool,
            ..TY
        },
    }];
    let input = [RegionBinding {
        input: "in",
        source: RegionSource::Input("boolean"),
    }];
    let instances = [Instance {
        id: "one",
        region: &REGION,
        bindings: &input,
        parameters: &[],
    }];
    let graph = RegionGraph {
        generation: 1,
        triggers: TRIGGERS,
        inputs: &bool_inputs,
        instances: &instances,
        outputs: &[],
        capabilities: &[],
    };
    let err = match build(&registry, &graph) {
        Err(err) => err,
        Ok(_) => panic!("type mismatch accepted"),
    };
    assert!(matches!(err.kind, CompileErrorKind::PortMismatch { .. }));
    let duplicate_nodes = [
        NodeSpec {
            id: "same",
            module: MODULE,
            parameters: PERIOD1,
            bindings: FIRST_BINDINGS,
            trigger: None,
        },
        NodeSpec {
            id: "same",
            module: MODULE,
            parameters: PERIOD1,
            bindings: FIRST_BINDINGS,
            trigger: None,
        },
    ];
    let region = Region {
        inputs: &["in"],
        nodes: &duplicate_nodes,
        outputs: &[],
    };
    let duplicates = [Instance {
        id: "one",
        region: &region,
        bindings: &input,
        parameters: &[],
    }];
    let err = match build(
        &registry,
        &RegionGraph {
            instances: &duplicates,
            ..graph
        },
    ) {
        Err(err) => err,
        Ok(_) => panic!("duplicate local node accepted"),
    };
    assert_eq!(err.kind, CompileErrorKind::DuplicateId);
    assert_eq!(prepares.load(Ordering::SeqCst), 0);
}

#[test]
fn checkpoint_identity_rejects_renames_and_reordering() {
    let (registry, _) = registry();
    let input = [RegionBinding {
        input: "in",
        source: RegionSource::Input("a"),
    }];
    let instance = |id, region| Instance {
        id,
        region,
        bindings: &input,
        parameters: &[],
    };
    // Both instances intentionally have identical topology and inputs: a
    // position-based name would make both the rename and reorder invisible.
    let instances = [instance("one", &REGION), instance("two", &REGION)];
    let graph = RegionGraph {
        generation: 1,
        triggers: TRIGGERS,
        inputs: INPUTS,
        instances: &instances,
        outputs: &[],
        capabilities: &[],
    };
    let mut original = build(&registry, &graph).unwrap();
    original.step(context(1, 0), &[Value::I64(10)], 0).unwrap();
    let checkpoint = original.checkpoint(1_000_000).unwrap();

    let mut identical = build(&registry, &graph).unwrap();
    identical.restore(&checkpoint).unwrap();
    assert_eq!(
        identical
            .step(context(2, 0), &[Value::I64(11)], 0)
            .unwrap()
            .values,
        &[Value::I64(11), Value::I64(11)]
    );

    let renamed_instances = [instance("renamed", &REGION), instance("two", &REGION)];
    let reordered_instances = [instance("two", &REGION), instance("one", &REGION)];
    let renamed_binding = [Binding {
        port: "in",
        source: Source::Node {
            id: "renamed-private",
            port: "out",
        },
    }];
    let renamed_nodes = [
        NodeSpec {
            id: "renamed-private",
            module: MODULE,
            parameters: PERIOD2,
            bindings: FIRST_BINDINGS,
            trigger: None,
        },
        NodeSpec {
            id: "published",
            module: MODULE,
            parameters: PERIOD1,
            bindings: &renamed_binding,
            trigger: None,
        },
    ];
    let renamed_region = Region {
        nodes: &renamed_nodes,
        ..REGION
    };
    let renamed_local = [instance("one", &renamed_region), instance("two", &REGION)];
    let reordered_nodes = [
        NodeSpec {
            id: "published",
            module: MODULE,
            parameters: PERIOD1,
            bindings: SECOND_BINDINGS,
            trigger: None,
        },
        NodeSpec {
            id: "private",
            module: MODULE,
            parameters: PERIOD2,
            bindings: FIRST_BINDINGS,
            trigger: None,
        },
    ];
    let reordered_region = Region {
        nodes: &reordered_nodes,
        ..REGION
    };
    let reordered_local = [instance("one", &reordered_region), instance("two", &REGION)];

    for candidate in [
        &renamed_instances,
        &reordered_instances,
        &renamed_local,
        &reordered_local,
    ] {
        let mut plan = build(
            &registry,
            &RegionGraph {
                instances: candidate,
                ..graph
            },
        )
        .unwrap();
        assert_eq!(
            plan.restore(&checkpoint),
            Err(CheckpointError::Incompatible)
        );
        assert_eq!(plan.snapshot().context, None);
        assert_eq!(
            plan.step(context(1, 0), &[Value::I64(12)], 0)
                .unwrap()
                .values,
            &[Value::Missing, Value::Missing]
        );
    }
}

#[test]
fn separator_ids_are_distinct_and_name_bytes_are_preflighted() {
    let (registry, prepares) = registry();
    let input = [RegionBinding {
        input: "in",
        source: RegionSource::Input("a"),
    }];
    let first_nodes = [NodeSpec {
        id: "c:δ",
        module: MODULE,
        parameters: PERIOD2,
        bindings: FIRST_BINDINGS,
        trigger: None,
    }];
    let second_nodes = [NodeSpec {
        id: "b:c:δ",
        module: MODULE,
        parameters: PERIOD2,
        bindings: FIRST_BINDINGS,
        trigger: None,
    }];
    let first_exports = [Export {
        name: "result",
        node: "c:δ",
        port: "out",
    }];
    let second_exports = [Export {
        name: "result",
        node: "b:c:δ",
        port: "out",
    }];
    let first_region = Region {
        inputs: &["in"],
        nodes: &first_nodes,
        outputs: &first_exports,
    };
    let second_region = Region {
        inputs: &["in"],
        nodes: &second_nodes,
        outputs: &second_exports,
    };
    let first = Instance {
        id: "a:b",
        region: &first_region,
        bindings: &input,
        parameters: &[],
    };
    let second = Instance {
        id: "a",
        region: &second_region,
        bindings: &input,
        parameters: &[],
    };
    let instances = [first, second];
    let graph = RegionGraph {
        generation: 1,
        triggers: TRIGGERS,
        inputs: INPUTS,
        instances: &instances,
        outputs: &[],
        capabilities: &[],
    };
    let mut both = build(&registry, &graph).unwrap();
    both.step(context(1, 0), &[Value::I64(1)], 0).unwrap();
    assert_eq!(
        both.step(context(2, 0), &[Value::I64(2)], 0)
            .unwrap()
            .values,
        &[Value::I64(2), Value::I64(2)]
    );
    let mut one = build(
        &registry,
        &RegionGraph {
            instances: &instances[..1],
            ..graph
        },
    )
    .unwrap();
    one.step(context(1, 0), &[Value::I64(4)], 0).unwrap();
    let saved = one.checkpoint(1_000_000).unwrap();
    let mut other = build(
        &registry,
        &RegionGraph {
            instances: &instances[1..],
            ..graph
        },
    )
    .unwrap();
    assert_eq!(other.restore(&saved), Err(CheckpointError::Incompatible));

    let long_id = "x".repeat(10_000);
    let long_instance = [Instance {
        id: &long_id,
        region: &first_region,
        bindings: &input,
        parameters: &[],
    }];
    let short_graph = RegionGraph {
        instances: &instances[..1],
        ..graph
    };
    let long_graph = RegionGraph {
        instances: &long_instance,
        ..graph
    };
    let required = |graph: &RegionGraph<'_>| match compile_regions(
        &registry,
        graph,
        Admission::new(1_000_000),
        0,
    ) {
        Err(CompileError {
            kind: CompileErrorKind::Budget { required, .. },
            ..
        }) => required,
        _ => panic!("expected expansion budget rejection"),
    };
    let short_required = required(&short_graph);
    let long_required = required(&long_graph);
    // Length prefix grows from one digit to five, in addition to the ID.
    assert_eq!(long_required - short_required, 10_000 - 3 + 4);
    let before = prepares.load(Ordering::SeqCst);
    assert!(matches!(
        compile_regions(
            &registry,
            &long_graph,
            Admission::new(1_000_000),
            long_required - 1
        ),
        Err(CompileError {
            kind: CompileErrorKind::Budget { .. },
            ..
        })
    ));
    assert_eq!(prepares.load(Ordering::SeqCst), before);
    assert!(compile_regions(
        &registry,
        &long_graph,
        Admission::new(1_000_000),
        long_required
    )
    .is_ok());
}

#[test]
fn bound_regions_restore_only_the_same_series_and_owner() {
    let (registry, _) = registry();
    let make_series = |symbol: &str| {
        let mut series = SeriesId::stock("venue", "board", symbol, "provider").unwrap();
        series.shape.channel = Channel::Trades;
        series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
        series.shape.quantity_unit = QuantityUnit::Shares;
        series.shape.adjustment = Adjustment::Raw;
        series.shape.resolution = Resolution::Event;
        series.shape.calendar = Some(Versioned {
            id: Label::new("calendar").unwrap(),
            version: 1,
        });
        series
    };
    let first = make_series("first");
    let second = make_series("second");
    let mut changed_source = second.clone();
    changed_source.source = SeriesSource::Provider(Label::new("different-provider").unwrap());
    let a = [RegionBinding {
        input: "in",
        source: RegionSource::Input("a"),
    }];
    let b = [RegionBinding {
        input: "in",
        source: RegionSource::Input("b"),
    }];
    let instances = [
        Instance {
            id: "one",
            region: &REGION,
            bindings: &a,
            parameters: &[],
        },
        Instance {
            id: "two",
            region: &REGION,
            bindings: &b,
            parameters: &[],
        },
    ];
    let graph = RegionGraph {
        generation: 1,
        triggers: &TRIGGERS[..2],
        inputs: &INPUTS[..2],
        instances: &instances,
        outputs: &[],
        capabilities: &[],
    };
    let owner = BoundIdentity {
        namespace: "workspace",
        instance: "owner",
    };
    // Bindings are intentionally reversed: returned handles follow binding
    // order, while step_series follows each trigger's declared input order.
    let compile = |second: &SeriesId, owner| {
        compile_bound_regions(
            &registry,
            &graph,
            Admission::new(1_000_000),
            1_000_000,
            owner,
            &[
                SeriesBinding {
                    input: "b",
                    series: second,
                    ty: TY,
                    calendar_interval: None,
                    time_policy: "events/v1",
                },
                SeriesBinding {
                    input: "a",
                    series: &first,
                    ty: TY,
                    calendar_interval: None,
                    time_policy: "events/v1",
                },
            ],
        )
        .unwrap()
    };
    let (mut active, handles) = compile(&second, owner);
    let (mut fresh, fresh_handles) = compile(&second, owner);
    assert!(active.state_compatible(&fresh));
    assert_ne!(handles, fresh_handles);
    assert!(matches!(
        active.step(context(1, 0), &[Value::I64(10)], 0),
        Err(StepError::BoundInputsRequired)
    ));
    assert!(matches!(
        active.step_series(
            context(1, 0),
            &[SeriesValue {
                handle: fresh_handles[1],
                value: Value::I64(10),
            }],
            0
        ),
        Err(StepError::InvalidSeriesHandle { .. })
    ));
    for (sequence, trigger, handle, value) in [(1, 0, handles[1], 10), (2, 1, handles[0], 20)] {
        assert_eq!(
            active
                .step_series(
                    context(sequence, trigger),
                    &[SeriesValue {
                        handle,
                        value: Value::I64(value),
                    }],
                    0
                )
                .unwrap()
                .values,
            &[Value::Missing, Value::Missing]
        );
    }
    let checkpoint = active.checkpoint(1_000_000).unwrap();
    fresh.restore(&checkpoint).unwrap();
    assert_eq!(fresh.snapshot(), active.snapshot());
    let saved_context = active.snapshot().context;
    let saved_values = active.snapshot().values.to_vec();

    assert!(matches!(
        compile_bound_regions(
            &registry,
            &graph,
            Admission::new(1_000_000),
            1_000_000,
            owner,
            &[]
        ),
        Err(CompileError {
            kind: CompileErrorKind::UnknownBinding,
            ..
        })
    ));
    assert!(matches!(
        compile_bound_regions(&registry, &graph, Admission::new(1_000_000), 0, owner, &[]),
        Err(CompileError {
            kind: CompileErrorKind::Budget { .. },
            ..
        })
    ));
    for (mut incompatible, _) in [
        compile(&changed_source, owner),
        compile(
            &second,
            BoundIdentity {
                namespace: "workspace",
                instance: "another-owner",
            },
        ),
    ] {
        assert!(!active.state_compatible(&incompatible));
        assert_eq!(
            incompatible.restore(&checkpoint),
            Err(CheckpointError::Incompatible)
        );
        assert_eq!(incompatible.snapshot().context, None);
    }
    assert_eq!(active.snapshot().context, saved_context);
    assert_eq!(active.snapshot().values, saved_values);

    for (sequence, trigger, slot, value, expected) in [
        (3, 0, 1, 11, [Value::I64(11), Value::Missing]),
        (4, 1, 0, 21, [Value::I64(11), Value::I64(21)]),
    ] {
        let active_snapshot = active
            .step_series(
                context(sequence, trigger),
                &[SeriesValue {
                    handle: handles[slot],
                    value: Value::I64(value),
                }],
                0,
            )
            .unwrap();
        let fresh_snapshot = fresh
            .step_series(
                context(sequence, trigger),
                &[SeriesValue {
                    handle: fresh_handles[slot],
                    value: Value::I64(value),
                }],
                0,
            )
            .unwrap();
        assert_eq!(active_snapshot, fresh_snapshot);
        assert_eq!(active_snapshot.values, expected);
    }
}
