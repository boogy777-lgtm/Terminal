//! Custom factory admission and candidate isolation; Rust workspace toolchain.
//! Repro: cargo test --offline --locked -p terminal-runtime --test declarative_isolation
use std::cell::RefCell;
use terminal_application::journal::Journal;
use terminal_domain::identity::{
    Adjustment, Label, PriceUnit, QuantityUnit, Resolution, SeriesId, Versioned,
};
use terminal_graph::*;
use terminal_runtime::declarative::{registry, BoundGraph, RecordedGraph};
use terminal_storage::memory::MemoryJournal;

const COUNT: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};
const OWNER: BoundIdentity<'static> = BoundIdentity {
    namespace: "test",
    instance: "isolation",
};
const CAPABILITY: &str = "fixture.compute";
const BUDGET: usize = 1_000_000;
const STREAM: &str = "graph.v1:4:test:isolation";

thread_local! {
    static OBSERVED: RefCell<Option<(MemoryJournal, Vec<u64>)>> = const { RefCell::new(None) };
}

struct Fixture;

impl Fixture {
    fn mode(parameters: &[Parameter<'_>]) -> Result<i64, String> {
        match parameters {
            [Parameter {
                name: "mode",
                value: Param::Int(mode @ 0..=3),
            }] => Ok(*mode),
            _ => Err("expected fixture mode 0..=3".into()),
        }
    }
}

impl Factory for Fixture {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest {
            module: ModuleRef {
                id: "fixture.isolation",
                version: 1,
            },
            api_version: MODULE_API_VERSION,
            state_version: 1,
            build: "fixture.isolation.v1",
            capabilities: &[CAPABILITY],
        }
    }

    fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
        let mode = Self::mode(parameters)?;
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
            storage_bytes: PreparedKernel::inline_storage_bytes::<FixtureKernel>(),
            scratch_words: 0,
            max_events: usize::from(mode == 3),
        })
    }

    fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
        PreparedKernel::new(FixtureKernel(Self::mode(parameters)?), 0_i64)
    }
}

struct FixtureKernel(i64);

impl Kernel for FixtureKernel {
    type State = i64;
    type Change = i64;

    fn process(
        &self,
        state: &i64,
        context: &StepContext,
        io: &mut KernelIo<'_>,
    ) -> Result<i64, KernelFault> {
        if context.sequence == 2 {
            match self.0 {
                1 => {
                    OBSERVED.with_borrow_mut(|observation| {
                        if let Some((journal, cursors)) = observation {
                            cursors.push(journal.cursor(STREAM).unwrap());
                        }
                    });
                    return Err(KernelFault::Rejected {
                        code: 42,
                        detail: 2,
                    });
                }
                2 => panic!("fixture replay panic"),
                _ => {}
            }
        }
        let Value::I64(value) = io.input(0)? else {
            return Err(KernelFault::Rejected {
                code: 43,
                detail: 0,
            });
        };
        let sum = *state + value;
        io.output(0, Value::I64(sum))?;
        if self.0 == 3 {
            io.emit(1, sum)?;
        }
        Ok(sum)
    }

    fn commit(&self, state: &mut i64, change: i64) {
        *state = change;
    }

    fn retained_heap_bytes(&self, _: &i64) -> Option<usize> {
        Some(0)
    }
}

fn series() -> SeriesId {
    let mut series = SeriesId::stock("venue", "board", "symbol", "provider").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.resolution = Resolution::Event;
    series.shape.calendar = Some(Versioned {
        id: Label::new("calendar").unwrap(),
        version: 1,
    });
    series
}

fn binding(series: &SeriesId) -> SeriesBinding<'_> {
    SeriesBinding {
        input: "source",
        series,
        ty: COUNT,
        calendar_interval: None,
        time_policy: "event/v1",
    }
}

fn document(generation: u64, mode: i64) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": "terminal.graph.v1",
        "generation": generation.to_string(),
        "triggers": [{"id": "tick", "kind": "bar_close"}],
        "inputs": [{"id": "source", "trigger": "tick",
                    "type": {"scalar": "i64", "unit": "count", "timeframe": "event"}}],
        "nodes": [{"id": "fixture", "module": "fixture.isolation", "version": 1,
                   "parameters": [{"name": "mode", "value": {"int": mode.to_string()}}],
                   "bindings": [{"port": "in", "source": {"input": "source"}}]}],
        "outputs": [{"node": "fixture", "port": "out"}]
    }))
    .unwrap()
}

fn custom_registry() -> Registry {
    let mut registry = registry().unwrap();
    registry.register(Fixture).unwrap();
    registry
}

#[test]
fn capabilities_are_owner_grants_not_document_claims() {
    let registry = custom_registry();
    let series = series();
    let bindings = [binding(&series)];
    let config = document(1, 0);
    assert!(BoundGraph::open(&registry, OWNER, &bindings, &[], &config, 8, BUDGET).is_err());
    let mut forged: serde_json::Value = serde_json::from_slice(&config).unwrap();
    forged["capabilities"] = serde_json::json!([CAPABILITY]);
    let forged = serde_json::to_vec(&forged).unwrap();
    assert!(BoundGraph::open(&registry, OWNER, &bindings, &[], &forged, 8, BUDGET).is_err());
    let mut graph = BoundGraph::open(
        &registry,
        OWNER,
        &bindings,
        &[CAPABILITY],
        &config,
        8,
        BUDGET,
    )
    .unwrap();
    let trigger = graph.trigger_id("tick").unwrap();
    graph.push(trigger, 1, 1, 0, &[Value::I64(5)]).unwrap();
    assert_eq!(graph.snapshot().values, &[Value::I64(5)]);

    let mut unprivileged: serde_json::Value = serde_json::from_slice(&config).unwrap();
    unprivileged["nodes"] = serde_json::json!([]);
    unprivileged["outputs"] = serde_json::json!([{"input": "source"}]);
    let unprivileged = serde_json::to_vec(&unprivileged).unwrap();
    let mut graph =
        BoundGraph::open(&registry, OWNER, &bindings, &[], &unprivileged, 8, BUDGET).unwrap();
    let trigger = graph.trigger_id("tick").unwrap();
    graph.push(trigger, 1, 1, 0, &[Value::I64(5)]).unwrap();
    assert!(graph.prepare(1, &document(2, 0)).is_err());
    let mut forged: serde_json::Value = serde_json::from_slice(&document(2, 0)).unwrap();
    forged["capabilities"] = serde_json::json!([CAPABILITY]);
    assert!(graph
        .prepare(1, &serde_json::to_vec(&forged).unwrap())
        .is_err());
    assert_eq!(graph.generation(), 1);
    assert_eq!(graph.snapshot().values, &[Value::I64(5)]);
    assert!(graph.activate(1).is_err());
    graph.push(trigger, 2, 2, 0, &[Value::I64(7)]).unwrap();
    assert_eq!(graph.snapshot().values, &[Value::I64(7)]);
}

#[test]
fn eventful_factory_is_rejected_before_it_can_run() {
    let registry = custom_registry();
    let series = series();
    let bindings = [binding(&series)];
    let eventful = document(1, 3);
    assert!(BoundGraph::open(
        &registry,
        OWNER,
        &bindings,
        &[CAPABILITY],
        &eventful,
        8,
        BUDGET
    )
    .is_err());
    let mut graph = BoundGraph::open(
        &registry,
        OWNER,
        &bindings,
        &[CAPABILITY],
        &document(1, 0),
        8,
        BUDGET,
    )
    .unwrap();
    let trigger = graph.trigger_id("tick").unwrap();
    graph.push(trigger, 1, 1, 0, &[Value::I64(5)]).unwrap();
    assert!(graph.prepare(1, &document(2, 3)).is_err());
    assert_eq!(graph.generation(), 1);
    assert_eq!(graph.snapshot().values, &[Value::I64(5)]);
    assert!(graph.activate(1).is_err());
    graph.push(trigger, 2, 2, 0, &[Value::I64(7)]).unwrap();
    assert_eq!(graph.snapshot().values, &[Value::I64(12)]);
    assert!(graph.snapshot().events.is_empty());
}

#[test]
fn replay_error_and_panic_abort_only_the_candidate() {
    for mode in [1, 2] {
        let registry = custom_registry();
        let series = series();
        let bindings = [binding(&series)];
        let mut graph = BoundGraph::open(
            &registry,
            OWNER,
            &bindings,
            &[CAPABILITY],
            &document(1, 0),
            8,
            BUDGET,
        )
        .unwrap();
        let trigger = graph.trigger_id("tick").unwrap();
        graph.push(trigger, 1, 1, 0, &[Value::I64(1)]).unwrap();
        graph.push(trigger, 2, 2, 0, &[Value::I64(2)]).unwrap();
        graph.prepare(1, &document(2, mode)).unwrap();
        assert_eq!(graph.catch_up(1).unwrap(), 1);
        assert_eq!(graph.snapshot().values, &[Value::I64(3)]);
        assert!(graph.catch_up(1).is_err(), "mode {mode}");
        assert_eq!(graph.generation(), 1);
        assert_eq!(graph.snapshot().values, &[Value::I64(3)]);
        assert_eq!(graph.snapshot().context.unwrap().sequence, 2);
        assert!(graph.snapshot().events.is_empty());
        assert!(
            graph.activate(1).is_err(),
            "aborted mode {mode} must not publish"
        );
        graph.push(trigger, 3, 3, 0, &[Value::I64(3)]).unwrap();
        assert_eq!(graph.generation(), 1);
        assert_eq!(graph.snapshot().values, &[Value::I64(6)]);
        assert_eq!(graph.snapshot().context.unwrap().sequence, 3);
        assert!(graph.activate(1).is_err());
        graph.push(trigger, 4, 4, 0, &[Value::I64(4)]).unwrap();
        assert_eq!(graph.snapshot().values, &[Value::I64(10)]);
    }
}

#[test]
fn recorded_kernel_failure_is_durable_before_evaluation_and_fences_owner() {
    let registry = custom_registry();
    let series = series();
    let bindings = [binding(&series)];
    let config = document(1, 1);
    let initial = || {
        BoundGraph::open(
            &registry,
            OWNER,
            &bindings,
            &[CAPABILITY],
            &config,
            8,
            BUDGET,
        )
        .unwrap()
    };
    let journal = MemoryJournal::default();
    let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
    let trigger = graph.graph().unwrap().trigger_id("tick").unwrap();
    assert_eq!(journal.cursor(STREAM).unwrap(), 1);
    graph.push(trigger, 1, 1, 0, &[Value::I64(5)]).unwrap();
    assert_eq!(journal.cursor(STREAM).unwrap(), 2);

    OBSERVED.with_borrow_mut(|observation| *observation = Some((journal.clone(), Vec::new())));
    for (sequence, values) in [
        (2, &[][..]),
        (1, &[Value::I64(5)][..]),
        (2, &[Value::Bool(true)][..]),
    ] {
        assert!(graph.push(trigger, sequence, 2, 0, values).is_err());
        assert_eq!(journal.cursor(STREAM).unwrap(), 2);
        assert_eq!(graph.graph().unwrap().snapshot().values, &[Value::I64(5)]);
    }
    OBSERVED.with_borrow(|observation| assert!(observation.as_ref().unwrap().1.is_empty()));
    assert!(matches!(
        graph.push(trigger, 2, 2, 0, &[Value::I64(7)]),
        Err(terminal_runtime::Error::Computation(_))
    ));
    OBSERVED.with_borrow(|observation| assert_eq!(observation.as_ref().unwrap().1, [3]));
    assert_eq!(journal.cursor(STREAM).unwrap(), 3);
    assert!(graph.graph().is_err());
    assert!(graph.push(trigger, 3, 3, 0, &[Value::I64(1)]).is_err());
    assert!(graph.prepare(1, &document(2, 0)).is_err());
    assert!(graph.prepare_rollback(1).is_err());
    assert!(graph.catch_up(1).is_err());
    assert!(graph.activate(1).is_err());
    assert!(graph.cancel().is_err());
    assert_eq!(journal.cursor(STREAM).unwrap(), 3);
    drop(graph);

    assert!(matches!(
        RecordedGraph::open(&journal, initial()),
        Err(terminal_runtime::Error::Computation(_))
    ));
    OBSERVED.with_borrow_mut(|observation| {
        assert_eq!(observation.take().unwrap().1, [3, 3]);
    });
    assert_eq!(journal.cursor(STREAM).unwrap(), 3);
}
