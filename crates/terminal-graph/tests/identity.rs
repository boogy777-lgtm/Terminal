use terminal_domain::identity::{
    Adjustment, Label, PriceBasis, PriceUnit, QuantityUnit, Resolution, SeriesId, SeriesSource,
    Versioned,
};
use terminal_graph::*;

const PRICE: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::FixedPrice {
        currency: *b"RUB",
        scale: 4,
    },
    timeframe: Timeframe::Bars {
        interval: Interval::Day,
        confirmed: true,
    },
};
const TRIGGERS: &[TriggerSpec<'_>] = &[TriggerSpec {
    id: "bar",
    kind: TriggerKind::BarClose,
}];
const INPUTS: &[InputSpec<'_>] = &[
    InputSpec {
        id: "close",
        trigger: "bar",
        ty: PRICE,
    },
    InputSpec {
        id: "other",
        trigger: "bar",
        ty: PRICE,
    },
];

fn series() -> SeriesId {
    let mut series = SeriesId::stock("venue", "board", "symbol", "source").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(version("calendar", 1));
    series
}
fn version(id: &str, version: u32) -> Versioned {
    Versioned {
        id: Label::new(id).unwrap(),
        version,
    }
}
fn make_plan(
    series: &SeriesId,
    owner: BoundIdentity<'_>,
    generation: u64,
    policy: &str,
    period: i64,
) -> (Plan, Vec<SeriesHandle>) {
    let mut registry = Registry::new();
    registry.register(EmaFactory).unwrap();
    let parameters = [Parameter {
        name: "period",
        value: Param::Int(period),
    }];
    let nodes = [NodeSpec {
        id: "ema",
        module: EmaFactory::MODULE,
        parameters: &parameters,
        bindings: &[Binding {
            port: "close",
            source: Source::Input("close"),
        }],
        trigger: None,
    }];
    let spec = GraphSpec {
        generation,
        triggers: TRIGGERS,
        inputs: INPUTS,
        nodes: &nodes,
        outputs: &[Source::Node {
            id: "ema",
            port: "ema",
        }],
        capabilities: &[],
    };
    compile_bound(
        &registry,
        &spec,
        Admission::new(1_000_000),
        owner,
        &[
            SeriesBinding {
                input: "other",
                series,
                ty: PRICE,
                calendar_interval: Some(Interval::Day),
                time_policy: policy,
            },
            SeriesBinding {
                input: "close",
                series,
                ty: PRICE,
                calendar_interval: Some(Interval::Day),
                time_policy: policy,
            },
        ],
    )
    .unwrap()
}
fn context(sequence: u64, generation: u64) -> StepContext {
    StepContext {
        trigger: TriggerId(0),
        sequence,
        journal_record: None,
        time: sequence as i64,
        revision: 0,
        generation,
        mode: Mode::Replay,
    }
}
fn owner<'a>(namespace: &'a str, instance: &'a str) -> BoundIdentity<'a> {
    BoundIdentity {
        namespace,
        instance,
    }
}
fn values(handles: &[SeriesHandle], close: i64) -> [SeriesValue; 2] {
    [
        SeriesValue {
            handle: handles[1],
            value: Value::I64(close),
        },
        SeriesValue {
            handle: handles[0],
            value: Value::I64(5),
        },
    ]
}
fn binding<'a>(input: &'a str, series: &'a SeriesId, ty: PortType) -> SeriesBinding<'a> {
    SeriesBinding {
        input,
        series,
        ty,
        calendar_interval: Some(Interval::Day),
        time_policy: "v1",
    }
}

#[test]
fn actual_bindings_isolate_compatibility_and_handles_before_downstream_execution() {
    let original = series();
    let (mut reference, handles) =
        make_plan(&original, owner("workspace", "instance"), 7, "close/v1", 3);
    let (mut same, same_handles) =
        make_plan(&original, owner("workspace", "instance"), 7, "close/v1", 3);
    assert!(reference.state_compatible(&same));
    assert_eq!(reference.node_warmup(NodeId(0)), Some(3));
    assert!(matches!(
        reference.step(context(1, 7), &[Value::I64(1), Value::I64(2)], 0),
        Err(StepError::BoundInputsRequired)
    ));
    assert!(matches!(
        reference.step_series(context(1, 7), &values(&same_handles, 1), 0),
        Err(StepError::InvalidSeriesHandle { .. })
    ));
    let mut swapped = values(&handles, 1);
    swapped.swap(0, 1);
    assert!(matches!(
        reference.step_series(context(1, 7), &swapped, 0),
        Err(StepError::InvalidSeriesHandle { .. })
    ));
    let mut invalid_value = values(&handles, 1);
    invalid_value[0].value = Value::Bool(true);
    assert!(matches!(
        reference.step_series(context(1, 7), &invalid_value, 0),
        Err(StepError::InputType { .. })
    ));
    assert!(matches!(
        reference.step_series(context(1, 8), &values(&handles, 1), 0),
        Err(StepError::WrongGeneration { .. })
    ));
    assert_eq!(reference.snapshot().context, None);
    let mut baseline = terminal_application::Ema::new(3);
    for (n, close) in [10, 20, 30, 40].into_iter().enumerate() {
        let a = reference
            .step_series(context(n as u64 + 1, 7), &values(&handles, close), 0)
            .unwrap()
            .values[0];
        let b = same
            .step_series(context(n as u64 + 1, 7), &values(&same_handles, close), 0)
            .unwrap()
            .values[0];
        assert_eq!(a, b);
        assert_eq!(a, baseline.update(close).map_or(Value::Missing, Value::F64));
        if n < 2 {
            assert_eq!(a, Value::Missing);
        }
    }

    let mut variants = Vec::new();
    let mut s = original.clone();
    s.source = SeriesSource::Provider(Label::new("other").unwrap());
    variants.push(s);
    let mut s = original.clone();
    s.shape.instrument.board = Label::new("other").unwrap();
    variants.push(s);
    let mut s = original.clone();
    s.shape.instrument.venue = Label::new("other").unwrap();
    variants.push(s);
    let mut s = original.clone();
    s.shape.instrument.code = Label::new("other").unwrap();
    variants.push(s);
    let mut s = original.clone();
    s.shape.quantity_unit = QuantityUnit::Lots;
    variants.push(s);
    let mut s = original.clone();
    s.shape.price_basis = PriceBasis::Bid;
    variants.push(s);
    let mut s = original.clone();
    s.shape.adjustment = Adjustment::CorporateActions(version("actions", 1));
    variants.push(s);
    let mut s = original.clone();
    s.shape.calendar = Some(version("calendar", 2));
    variants.push(s);
    for variant in variants {
        let (candidate, _) = make_plan(&variant, owner("workspace", "instance"), 7, "close/v1", 3);
        assert!(!reference.state_compatible(&candidate));
    }
    for candidate in [
        make_plan(&original, owner("other", "instance"), 7, "close/v1", 3).0,
        make_plan(&original, owner("workspace", "other"), 7, "close/v1", 3).0,
        make_plan(&original, owner("workspace", "instance"), 8, "close/v1", 3).0,
        make_plan(&original, owner("workspace", "instance"), 7, "close/v2", 3).0,
        make_plan(&original, owner("workspace", "instance"), 7, "close/v1", 4).0,
    ] {
        assert!(!reference.state_compatible(&candidate));
    }
}

fn delay(series: &SeriesId, owner: BoundIdentity<'_>) -> (Plan, Vec<SeriesHandle>) {
    let mut registry = Registry::new();
    registry.register(DelayFactory).unwrap();
    let params = [
        Parameter {
            name: "type",
            value: Param::Port(PRICE),
        },
        Parameter {
            name: "initial",
            value: Param::Value(Value::I64(0)),
        },
    ];
    let nodes = [NodeSpec {
        id: "delay",
        module: DelayFactory::MODULE,
        parameters: &params,
        bindings: &[Binding {
            port: "next",
            source: Source::Input("close"),
        }],
        trigger: Some("bar"),
    }];
    let spec = GraphSpec {
        generation: 7,
        triggers: TRIGGERS,
        inputs: &INPUTS[..1],
        nodes: &nodes,
        outputs: &[Source::Node {
            id: "delay",
            port: "previous",
        }],
        capabilities: &[],
    };
    compile_bound(
        &registry,
        &spec,
        Admission::new(100_000),
        owner,
        &[SeriesBinding {
            input: "close",
            series,
            ty: PRICE,
            calendar_interval: Some(Interval::Day),
            time_policy: "close/v1",
        }],
    )
    .unwrap()
}

#[test]
fn checkpoint_restore_requires_actual_series_and_owner() {
    let original = series();
    let (mut a, handles) = delay(&original, owner("owner", "one"));
    a.step_series(
        context(1, 7),
        &[SeriesValue {
            handle: handles[0],
            value: Value::I64(42),
        }],
        0,
    )
    .unwrap();
    let checkpoint = a.checkpoint(100_000).unwrap();
    let (mut compatible, new_handles) = delay(&original, owner("owner", "one"));
    compatible.restore(&checkpoint).unwrap();
    assert_eq!(
        compatible
            .step_series(
                context(2, 7),
                &[SeriesValue {
                    handle: new_handles[0],
                    value: Value::I64(7)
                }],
                0
            )
            .unwrap()
            .values,
        &[Value::I64(42)]
    );
    let mut changed = original.clone();
    changed.shape.calendar = Some(version("calendar", 2));
    let (mut different, _) = delay(&changed, owner("owner", "one"));
    assert_eq!(
        different.restore(&checkpoint),
        Err(CheckpointError::Incompatible)
    );
    let (mut foreign, _) = delay(&original, owner("owner", "two"));
    assert_eq!(
        foreign.restore(&checkpoint),
        Err(CheckpointError::Incompatible)
    );
    assert_eq!(foreign.snapshot().context, None);
}

#[test]
fn incomplete_unknown_duplicate_and_wrong_typed_bindings_fail_at_compile() {
    let registry = Registry::new();
    let spec = GraphSpec {
        generation: 1,
        triggers: TRIGGERS,
        inputs: INPUTS,
        nodes: &[],
        outputs: &[Source::Input("close")],
        capabilities: &[],
    };
    let good = series();
    let o = owner("owner", "instance");
    let compile = |bindings: &[SeriesBinding<'_>]| {
        compile_bound(&registry, &spec, Admission::new(100_000), o, bindings)
            .err()
            .unwrap()
            .kind
    };
    assert_eq!(
        compile(&[binding("close", &good, PRICE)]),
        CompileErrorKind::UnknownBinding
    );
    assert_eq!(
        compile(&[
            binding("close", &good, PRICE),
            binding("close", &good, PRICE)
        ]),
        CompileErrorKind::DuplicateId
    );
    assert_eq!(
        compile(&[
            binding("missing", &good, PRICE),
            binding("other", &good, PRICE)
        ]),
        CompileErrorKind::UnknownBinding
    );
    let wrong = PortType {
        unit: Unit::Count,
        ..PRICE
    };
    assert!(matches!(
        compile(&[
            binding("close", &good, wrong),
            binding("other", &good, PRICE)
        ]),
        CompileErrorKind::PortMismatch { .. }
    ));
    let mut incomplete = good.clone();
    incomplete.shape.calendar = None;
    assert!(matches!(
        compile(&[
            binding("close", &incomplete, PRICE),
            binding("other", &good, PRICE)
        ]),
        CompileErrorKind::InvalidDefinition(_)
    ));
    let mut wrong_currency = good.clone();
    wrong_currency.shape.price_unit = PriceUnit::Currency(Label::new("USD").unwrap());
    assert!(matches!(
        compile(&[
            binding("close", &wrong_currency, PRICE),
            binding("other", &good, PRICE)
        ]),
        CompileErrorKind::InvalidDefinition("series price currency")
    ));
    let mut wrong_resolution = good.clone();
    wrong_resolution.shape.resolution = Resolution::Seconds(60_u32.try_into().unwrap());
    assert!(matches!(
        compile(&[
            binding("close", &wrong_resolution, PRICE),
            binding("other", &good, PRICE)
        ]),
        CompileErrorKind::InvalidDefinition("series resolution")
    ));
}

#[test]
fn calendar_interval_is_explicitly_resolved_without_guessing_rule_names() {
    let registry = Registry::new();
    let source = series();
    let check = |source: &SeriesId, timeframe, proof| {
        let ty = PortType { timeframe, ..PRICE };
        let inputs = [InputSpec {
            id: "close",
            trigger: "bar",
            ty,
        }];
        let spec = GraphSpec {
            generation: 1,
            triggers: TRIGGERS,
            inputs: &inputs,
            nodes: &[],
            outputs: &[Source::Input("close")],
            capabilities: &[],
        };
        let bound = [SeriesBinding {
            input: "close",
            series: source,
            ty,
            calendar_interval: proof,
            time_policy: "policy/v1",
        }];
        compile_bound(
            &registry,
            &spec,
            Admission::new(100_000),
            owner("n", "i"),
            &bound,
        )
        .map(|_| ())
        .map_err(|error| error.kind)
    };
    let bars = |interval| Timeframe::Bars {
        interval,
        confirmed: true,
    };
    assert!(check(&source, bars(Interval::Day), Some(Interval::Day)).is_ok());
    assert_eq!(
        check(&source, bars(Interval::Day), None),
        Err(CompileErrorKind::InvalidDefinition("series resolution"))
    );
    assert_eq!(
        check(&source, bars(Interval::Minutes(5)), Some(Interval::Day)),
        Err(CompileErrorKind::InvalidDefinition("series resolution"))
    );
    // The rule name is deliberately unchanged: the typed resolver result,
    // rather than the label "day", is authoritative at this boundary.
    assert!(check(
        &source,
        bars(Interval::Minutes(5)),
        Some(Interval::Minutes(5))
    )
    .is_ok());
    let mut fixed = source.clone();
    fixed.shape.resolution = Resolution::Seconds(300_u32.try_into().unwrap());
    assert!(check(&fixed, bars(Interval::Minutes(5)), None).is_ok());
    assert_eq!(
        check(
            &fixed,
            bars(Interval::Minutes(5)),
            Some(Interval::Minutes(5))
        ),
        Err(CompileErrorKind::InvalidDefinition("series resolution"))
    );
    assert_eq!(
        check(&fixed, bars(Interval::Minutes(1)), None),
        Err(CompileErrorKind::InvalidDefinition("series resolution"))
    );
    fixed.shape.resolution = Resolution::Event;
    assert!(check(&fixed, Timeframe::Event, None).is_ok());
    assert_eq!(
        check(&fixed, Timeframe::Event, Some(Interval::Day)),
        Err(CompileErrorKind::InvalidDefinition("series resolution"))
    );
}

struct External(&'static str);
impl Factory for External {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: ModuleRef {
                id: "external.copy",
                version: 1,
            },
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: self.0,
            capabilities: &[],
        }
    }
    fn describe(&self, _: &[Parameter<'_>]) -> Result<NodeContract, String> {
        Ok(NodeContract {
            inputs: vec![Port {
                name: "input",
                ty: PRICE,
            }],
            outputs: vec![Port {
                name: "output",
                ty: PRICE,
            }],
            timing: Timing::Instant,
            warmup_events: 0,
            storage_bytes: PreparedKernel::inline_storage_bytes::<ExternalKernel>(),
            scratch_words: 0,
            max_events: 0,
        })
    }
    fn prepare(&self, _: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(ExternalKernel, ())
    }
}
struct ExternalKernel;
impl Kernel for ExternalKernel {
    type State = ();
    type Change = ();
    fn process(&self, _: &(), _: &StepContext, io: &mut KernelIo<'_>) -> Result<(), KernelFault> {
        let value = io.input(0)?;
        io.output(0, value)
    }
    fn commit(&self, _: &mut (), _: ()) {}
    fn retained_heap_bytes(&self, _: &()) -> Option<usize> {
        Some(0)
    }
}

#[test]
fn external_factory_build_and_dense_execution_share_the_real_plan() {
    let series = series();
    let nodes = [NodeSpec {
        id: "copy",
        module: ModuleRef {
            id: "external.copy",
            version: 1,
        },
        parameters: &[],
        bindings: &[Binding {
            port: "input",
            source: Source::Input("close"),
        }],
        trigger: None,
    }];
    let spec = GraphSpec {
        generation: 7,
        triggers: TRIGGERS,
        inputs: &INPUTS[..1],
        nodes: &nodes,
        outputs: &[Source::Node {
            id: "copy",
            port: "output",
        }],
        capabilities: &[],
    };
    let binding = [SeriesBinding {
        input: "close",
        series: &series,
        ty: PRICE,
        calendar_interval: Some(Interval::Day),
        time_policy: "v1",
    }];
    let make = |build| {
        let mut registry = Registry::new();
        registry.register(External(build)).unwrap();
        compile_bound(
            &registry,
            &spec,
            Admission::new(100_000),
            owner("n", "i"),
            &binding,
        )
        .unwrap()
    };
    let (mut plan, handles) = make("build-a");
    let (other, _) = make("build-b");
    assert!(!plan.state_compatible(&other));
    let bytes = plan.allocated_bytes();
    for sequence in 1..=100 {
        let output = plan
            .step_series(
                context(sequence, 7),
                &[SeriesValue {
                    handle: handles[0],
                    value: Value::I64(sequence as i64),
                }],
                0,
            )
            .unwrap();
        assert_eq!(output.values, &[Value::I64(sequence as i64)]);
        assert_eq!(plan.allocated_bytes(), bytes);
    }
}

#[test]
fn bound_identity_and_scratch_are_included_in_admission() {
    let registry = Registry::new();
    let spec = GraphSpec {
        generation: 1,
        triggers: TRIGGERS,
        inputs: &INPUTS[..1],
        nodes: &[],
        outputs: &[Source::Input("close")],
        capabilities: &[],
    };
    let source = series();
    let bindings = [binding("close", &source, PRICE)];
    let make = |limit| {
        compile_bound(
            &registry,
            &spec,
            Admission::new(limit),
            owner("n", "i"),
            &bindings,
        )
    };
    let bytes = make(100_000).unwrap().0.allocated_bytes();
    assert_eq!(make(bytes).unwrap().0.allocated_bytes(), bytes);
    assert!(matches!(
        make(bytes - 1),
        Err(CompileError {
            kind: CompileErrorKind::Budget { .. },
            ..
        })
    ));
}
