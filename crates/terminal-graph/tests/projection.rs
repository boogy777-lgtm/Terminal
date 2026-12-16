use terminal_domain::identity::{Adjustment, Label, PriceUnit, QuantityUnit, SeriesId, Versioned};
use terminal_graph::*;

const PRICE: PortType = EmaFactory::DEFAULT_CLOSE;
const TRIGGERS: &[TriggerSpec<'_>] = &[
    TriggerSpec {
        id: "left",
        kind: TriggerKind::BarClose,
    },
    TriggerSpec {
        id: "right",
        kind: TriggerKind::BarClose,
    },
    TriggerSpec {
        id: "unexported",
        kind: TriggerKind::BarClose,
    },
];
const INPUTS: &[InputSpec<'_>] = &[
    InputSpec {
        id: "a",
        trigger: "left",
        ty: PRICE,
    },
    InputSpec {
        id: "b",
        trigger: "right",
        ty: PRICE,
    },
    InputSpec {
        id: "c",
        trigger: "unexported",
        ty: PRICE,
    },
];

#[derive(Clone, Copy)]
enum KernelKind {
    Ema,
    Delay,
}

fn series() -> SeriesId {
    let mut series = SeriesId::stock("venue", "board", "symbol", "provider").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(Versioned {
        id: Label::new("calendar").unwrap(),
        version: 1,
    });
    series
}

fn build_plan(
    series: &SeriesId,
    kind: KernelKind,
    exported: bool,
    generation: u64,
    instance: &str,
    policy: &str,
) -> (Plan, Vec<SeriesHandle>) {
    let mut registry = Registry::new();
    let ema_params = [Parameter {
        name: "period",
        value: Param::Int(2),
    }];
    let delay_params = [
        Parameter {
            name: "type",
            value: Param::Port(PRICE),
        },
        Parameter {
            name: "initial",
            value: Param::Value(Value::I64(0)),
        },
    ];
    let (module, parameters, input_port, output_port) = match kind {
        KernelKind::Ema => {
            registry.register(EmaFactory).unwrap();
            (EmaFactory::MODULE, &ema_params[..], "close", "ema")
        }
        KernelKind::Delay => {
            registry.register(DelayFactory).unwrap();
            (DelayFactory::MODULE, &delay_params[..], "next", "previous")
        }
    };
    let left_binding = [Binding {
        port: input_port,
        source: Source::Input("a"),
    }];
    let right_binding = [Binding {
        port: input_port,
        source: Source::Input("b"),
    }];
    let nodes = [
        NodeSpec {
            id: "left_node",
            module,
            parameters,
            bindings: &left_binding,
            trigger: Some("left"),
        },
        NodeSpec {
            id: "right_node",
            module,
            parameters,
            bindings: &right_binding,
            trigger: Some("right"),
        },
    ];
    let left = Source::Node {
        id: "left_node",
        port: output_port,
    };
    let right = Source::Node {
        id: "right_node",
        port: output_port,
    };
    // Both direct inputs and node results have nonadjacent aliases.
    let outputs = [
        Source::Input("a"),
        left,
        Source::Input("b"),
        Source::Input("a"),
        right,
        left,
        Source::Input("b"),
        right,
    ];
    let spec = GraphSpec {
        generation,
        triggers: TRIGGERS,
        inputs: INPUTS,
        nodes: &nodes,
        outputs: if exported { &outputs } else { &[] },
        capabilities: &[],
    };
    let bindings: Vec<_> = INPUTS
        .iter()
        .map(|input| SeriesBinding {
            input: input.id,
            series,
            ty: PRICE,
            calendar_interval: Some(Interval::Day),
            time_policy: policy,
        })
        .collect();
    let owner = BoundIdentity {
        namespace: "demo",
        instance,
    };
    let compile = |limit| compile_bound(&registry, &spec, Admission::new(limit), owner, &bindings);
    let (plan, _) = compile(1_000_000).unwrap();
    let exact = plan.allocated_bytes();
    drop(plan);
    assert!(compile(exact - 1).is_err());
    compile(exact).unwrap()
}

fn context(trigger: usize, sequence: u64, generation: u64) -> StepContext {
    StepContext {
        trigger: TriggerId(trigger),
        sequence,
        journal_record: None,
        time: (sequence * 100) as i64,
        revision: sequence + 10,
        generation,
        mode: Mode::Live,
    }
}

fn step(plan: &mut Plan, handle: SeriesHandle, context: StepContext, value: Value) {
    plan.step_series(context, &[SeriesValue { handle, value }], 0)
        .unwrap();
}

fn work(plan: &Plan, nodes: usize, inputs: usize, writes: usize) {
    let work = plan.last_work().expect("committed work");
    assert_eq!(work.nodes, nodes);
    assert_eq!(work.inputs, inputs);
    assert_eq!(work.output_writes, writes);
    assert_eq!(work.output_scans, 0);
}

type State = (Option<StepContext>, Vec<Value>, Vec<Event>);

fn state(plan: &Plan) -> State {
    let snapshot = plan.snapshot();
    (
        snapshot.context,
        snapshot.values.to_vec(),
        snapshot.events.to_vec(),
    )
}

#[test]
fn sparse_projection_keeps_equal_price_steps_and_independent_triggers() {
    let series = series();
    let (mut plan, handles) = build_plan(&series, KernelKind::Ema, true, 7, "desk", "v1");
    assert_eq!(plan.last_work(), None);
    step(&mut plan, handles[0], context(0, 1, 7), Value::I64(100));
    work(&plan, 1, 1, 4);
    assert_eq!(
        plan.snapshot().values,
        &[
            Value::I64(100),
            Value::Missing,
            Value::Missing,
            Value::I64(100),
            Value::Missing,
            Value::Missing,
            Value::Missing,
            Value::Missing
        ]
    );

    // Even an identical value is a new observation: the EMA warms up and the
    // sequence, event time and revision all advance.
    let second = context(0, 2, 7);
    step(&mut plan, handles[0], second, Value::I64(100));
    work(&plan, 1, 1, 4);
    assert_eq!(plan.snapshot().context, Some(second));
    assert_eq!(
        plan.snapshot().values,
        &[
            Value::I64(100),
            Value::F64(100.0),
            Value::Missing,
            Value::I64(100),
            Value::Missing,
            Value::F64(100.0),
            Value::Missing,
            Value::Missing
        ]
    );
    step(&mut plan, handles[1], context(1, 3, 7), Value::I64(300));
    step(&mut plan, handles[1], context(1, 4, 7), Value::I64(300));
    work(&plan, 1, 1, 4);
    assert_eq!(
        plan.snapshot().values,
        &[
            Value::I64(100),
            Value::F64(100.0),
            Value::I64(300),
            Value::I64(100),
            Value::F64(300.0),
            Value::F64(100.0),
            Value::I64(300),
            Value::F64(300.0)
        ]
    );

    let before = state(&plan);
    let prior_work = plan.last_work();
    assert!(matches!(
        plan.step_series(
            context(0, 5, 7),
            &[SeriesValue {
                handle: handles[0],
                value: Value::Bool(true)
            }],
            0
        ),
        Err(StepError::InputType { .. })
    ));
    assert_eq!(state(&plan), before);
    assert_eq!(plan.last_work(), prior_work);
    step(&mut plan, handles[2], context(2, 5, 7), Value::I64(500));
    work(&plan, 0, 1, 0);
    assert_eq!(plan.snapshot().values, before.1);
    assert_eq!(plan.snapshot().context, Some(context(2, 5, 7)));
}

#[test]
fn checkpoint_reprojects_all_slots_and_subsequent_writes_remain_sparse() {
    let series = series();
    // EmaFactory intentionally has no checkpoint codec; DelayFactory does.
    let (mut plan, handles) = build_plan(&series, KernelKind::Delay, true, 7, "desk", "v1");
    for (trigger, sequence, value) in [(0, 1, 12), (1, 2, 24), (0, 3, 14), (1, 4, 30)] {
        step(
            &mut plan,
            handles[trigger],
            context(trigger, sequence, 7),
            Value::I64(value),
        );
        work(&plan, 1, 1, 4);
    }
    let retained = state(&plan);
    assert_eq!(
        retained.1,
        [
            Value::I64(14),
            Value::I64(12),
            Value::I64(30),
            Value::I64(14),
            Value::I64(24),
            Value::I64(12),
            Value::I64(30),
            Value::I64(24)
        ]
    );
    let checkpoint = plan.checkpoint(1_000_000).unwrap();
    step(&mut plan, handles[0], context(0, 5, 7), Value::I64(77));
    step(&mut plan, handles[1], context(1, 6, 7), Value::I64(88));
    assert_ne!(state(&plan).1, retained.1);
    plan.restore(&checkpoint).unwrap();
    assert_eq!(plan.last_work(), None);
    assert_eq!(state(&plan), retained);
    step(&mut plan, handles[0], context(0, 5, 7), Value::I64(15));
    work(&plan, 1, 1, 4);
    assert_eq!(
        plan.snapshot().values,
        &[
            Value::I64(15),
            Value::I64(14),
            Value::I64(30),
            Value::I64(15),
            Value::I64(24),
            Value::I64(14),
            Value::I64(30),
            Value::I64(24)
        ]
    );
    step(&mut plan, handles[1], context(1, 6, 7), Value::I64(31));
    work(&plan, 1, 1, 4);
    assert_eq!(
        plan.snapshot().values,
        &[
            Value::I64(15),
            Value::I64(14),
            Value::I64(31),
            Value::I64(15),
            Value::I64(30),
            Value::I64(14),
            Value::I64(31),
            Value::I64(30)
        ]
    );

    for (generation, instance, policy) in [(7, "other", "v1"), (7, "desk", "v2"), (8, "desk", "v1")]
    {
        let (mut other, other_handles) = build_plan(
            &series,
            KernelKind::Delay,
            true,
            generation,
            instance,
            policy,
        );
        step(
            &mut other,
            other_handles[0],
            context(0, 1, generation),
            Value::I64(99),
        );
        let before = state(&other);
        let prior_work = other.last_work();
        assert_eq!(
            other.restore(&checkpoint),
            Err(CheckpointError::Incompatible)
        );
        assert_eq!(state(&other), before);
        assert_eq!(other.last_work(), prior_work);
    }
}

#[test]
fn empty_projection_performs_no_output_work() {
    let series = series();
    let (mut plan, handles) = build_plan(&series, KernelKind::Ema, false, 7, "desk", "v1");
    assert_eq!(plan.last_work(), None);
    step(&mut plan, handles[0], context(0, 1, 7), Value::I64(100));
    work(&plan, 1, 1, 0);
    assert!(plan.snapshot().values.is_empty());
}
