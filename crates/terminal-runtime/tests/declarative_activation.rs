use serde_json::{json, Value as Json};
use std::{sync::mpsc, thread};
use terminal_application::journal::Journal;
use terminal_domain::identity::{
    Adjustment, Channel, Label, PriceBasis, PriceUnit, QuantityUnit, Resolution, SeriesId,
    Versioned,
};
use terminal_graph::{
    BoundIdentity, Event, Interval, Mode, PortType, Registry, Scalar, SeriesBinding, StepContext,
    Timeframe, Unit, Value,
};
use terminal_runtime::declarative::{registry, BoundGraph, RecordedGraph};
use terminal_runtime::Error;

#[path = "support/fault.rs"]
mod fault;
use fault::FailOne;

const BUDGET: usize = 8 * 1024 * 1024;
const CAPACITY: usize = 512;
const SPREAD: &str = include_str!("../../../instances/graphs/spread.json");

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

fn binding(series: &SeriesId) -> SeriesBinding<'_> {
    SeriesBinding {
        input: "close",
        series,
        ty: PortType {
            scalar: Scalar::I64,
            unit: Unit::FixedPrice {
                currency: *b"RUB",
                scale: 4,
            },
            timeframe: Timeframe::Bars {
                interval: Interval::Day,
                confirmed: true,
            },
        },
        calendar_interval: Some(Interval::Day),
        time_policy: "v1",
    }
}

fn document(generation: u64, period: u64) -> Vec<u8> {
    let mut doc: Json = serde_json::from_str(SPREAD).unwrap();
    doc["generation"] = json!(generation.to_string());
    doc["nodes"][0]["parameters"][0]["value"]["int"] = json!(period.to_string());
    doc["nodes"].as_array_mut().unwrap().truncate(1);
    doc["outputs"] = json!([{"node": "fast", "port": "ema"}]);
    serde_json::to_vec(&doc).unwrap()
}

fn open<'a>(
    registry: &'a Registry,
    bindings: &'a [SeriesBinding<'a>],
    document: &[u8],
    capacity: usize,
    budget: usize,
) -> Result<BoundGraph<'a>, Error> {
    BoundGraph::open(
        registry,
        BoundIdentity {
            namespace: "workspace",
            instance: "main",
        },
        bindings,
        &[],
        document,
        capacity,
        budget,
    )
}

type State = (u64, u64, Option<StepContext>, Vec<Value>, Vec<Event>);

fn state(graph: &BoundGraph<'_>) -> State {
    let snapshot = graph.snapshot();
    (
        graph.generation(),
        graph.plan_hash(),
        snapshot.context,
        snapshot.values.to_vec(),
        snapshot.events.to_vec(),
    )
}

#[test]
fn recorded_count_ema_replays_resets_without_discarding_exact_source_counts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("counts.sqlite");
    let registry = registry().unwrap();
    let mut counts = series();
    counts.shape.channel = Channel::Context;
    counts.shape.price_basis = PriceBasis::NotApplicable;
    counts.shape.price_unit = PriceUnit::NotApplicable;
    counts.shape.quantity_unit = QuantityUnit::Contracts;
    counts.shape.resolution = Resolution::Event;
    let mut continuity = counts.clone();
    continuity.shape.channel = Channel::Metadata;
    continuity.shape.quantity_unit = QuantityUnit::NotApplicable;
    let bindings = [
        SeriesBinding {
            input: "net",
            series: &counts,
            ty: PortType {
                scalar: Scalar::I64,
                unit: Unit::Count,
                timeframe: Timeframe::Event,
            },
            calendar_interval: None,
            time_policy: "position.cut.v1",
        },
        SeriesBinding {
            input: "gap",
            series: &continuity,
            ty: PortType {
                scalar: Scalar::Bool,
                unit: Unit::None,
                timeframe: Timeframe::Event,
            },
            calendar_interval: None,
            time_policy: "position.cut.v1",
        },
    ];
    let document = br#"{
        "schema":"terminal.graph.v1","generation":"1",
        "triggers":[{"id":"position","kind":"research"}],
        "inputs":[
          {"id":"net","trigger":"position","type":{"scalar":"i64","unit":"count","timeframe":"event"}},
          {"id":"gap","trigger":"position","type":{"scalar":"bool","unit":"none","timeframe":"event"}}
        ],
        "nodes":[{"id":"trend","module":"indicator.ema","version":1,"trigger":"position",
          "parameters":[{"name":"period","value":{"int":"2"}},
                        {"name":"close_type","value":{"port":{"scalar":"i64","unit":"count","timeframe":"event"}}}],
          "bindings":[{"port":"close","source":{"input":"net"}},{"port":"gap_before","source":{"input":"gap"}}]}],
        "outputs":[{"node":"trend","port":"ema"}]
    }"#;
    let initial = || open(&registry, &bindings, document, CAPACITY, BUDGET).unwrap();
    let journal = terminal_storage::SqliteJournal::open(&path).unwrap();
    let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
    let trigger = graph.graph().unwrap().trigger_id("position").unwrap();
    let large = (1_i64 << 53) + 1;
    for (i, (net, gap, expected)) in [
        (-4, Value::Bool(false), Value::Missing),
        (-2, Value::Bool(false), Value::F64(-3.)),
        (2, Value::Bool(true), Value::Missing),
        (4, Value::Bool(false), Value::F64(3.)),
        (large, Value::Bool(false), Value::Missing),
        (1, Value::Bool(false), Value::Missing),
        (-1, Value::Bool(false), Value::F64(0.)),
        (-100, Value::Missing, Value::Missing),
    ]
    .into_iter()
    .enumerate()
    {
        let sequence = i as u64 + 1;
        graph
            .push(
                trigger,
                sequence,
                sequence as i64,
                1,
                &[Value::I64(net), gap],
            )
            .unwrap();
        assert_eq!(graph.graph().unwrap().snapshot().values, [expected]);
    }
    let saved = state(graph.graph().unwrap());
    let records = journal.read("graph.v1:9:workspace:main", 0, 9).unwrap();
    assert_eq!(records.len(), 9);
    assert!(std::str::from_utf8(&records[5].payload)
        .unwrap()
        .contains(&large.to_string()));
    drop(graph);
    drop(journal);

    let journal = terminal_storage::SqliteJournal::open(&path).unwrap();
    let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
    let restored = state(graph.graph().unwrap());
    assert_eq!(
        (restored.0, restored.1, restored.3, restored.4),
        (saved.0, saved.1, saved.3, saved.4)
    );
    for (sequence, net, expected) in [(9, -6, Value::Missing), (10, -2, Value::F64(-4.))] {
        graph
            .push(
                trigger,
                sequence,
                sequence as i64,
                1,
                &[Value::I64(net), Value::Bool(false)],
            )
            .unwrap();
        assert_eq!(graph.graph().unwrap().snapshot().values, [expected]);
    }
}

fn push(graph: &mut BoundGraph<'_>, sequence: u64) {
    let tick = graph.trigger_id("tick").unwrap();
    graph
        .push(
            tick,
            sequence,
            sequence as i64,
            1,
            &[Value::I64(10_000 + sequence as i64)],
        )
        .unwrap();
}

// Closed-form weighted sum, independent of the graph's incremental update.
fn assert_ema(graph: &BoundGraph<'_>, period: u64, through: u64) {
    let alpha = 2.0 / (period as f64 + 1.0);
    let decay = 1.0 - alpha;
    let tail = through - period;
    let seed = 10_000.0 + (period + 1) as f64 / 2.0;
    let expected = seed * decay.powi(tail as i32)
        + (period + 1..=through)
            .map(|n| alpha * (10_000 + n) as f64 * decay.powi((through - n) as i32))
            .sum::<f64>();
    let [Value::F64(actual)] = graph.snapshot().values else {
        panic!("expected warmed EMA at sequence {through}");
    };
    assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}");
}

fn replay(graph: &mut BoundGraph<'_>, sequences: impl IntoIterator<Item = u64>) {
    for sequence in sequences {
        push(graph, sequence);
    }
}

fn assert_same_values_and_cursor(actual: State, mut expected: State, mode: Mode) {
    assert!(actual.4.is_empty());
    assert!(expected.4.is_empty());
    expected.2.as_mut().unwrap().mode = mode;
    assert_eq!(actual, expected);
}

#[test]
fn warmup_interleaves_ingress_and_rollback_replays_to_current_cursor() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let first = document(1, 200);
    let second = document(2, 233);
    let third = document(3, 200);
    let mut graph = open(&registry, &bindings, &first, CAPACITY, BUDGET).unwrap();
    let mut baseline = open(&registry, &bindings, &second, CAPACITY, BUDGET).unwrap();
    assert!(graph.preparation().is_none());
    assert_eq!(graph.last_activation(), None);

    replay(&mut graph, 1..=199);
    assert_eq!(graph.snapshot().values, &[Value::Missing]);
    push(&mut graph, 200);
    assert_ema(&graph, 200, 200);
    replay(&mut graph, 201..=210);
    let before = state(&graph);

    assert!(graph.prepare(0, &second).is_err());
    assert_eq!(state(&graph), before);
    assert!(graph.prepare(1, &document(3, 233)).is_err());
    assert_eq!(state(&graph), before);
    graph.prepare(1, &second).unwrap();
    let preparation = graph.preparation().unwrap();
    assert_eq!(preparation.owner.namespace, "workspace");
    assert_eq!(preparation.owner.instance, "main");
    assert_eq!(preparation.bindings.len(), 1);
    let actual_binding = &preparation.bindings[0];
    assert_eq!(actual_binding.input, bindings[0].input);
    assert_eq!(actual_binding.series, bindings[0].series);
    assert_eq!(actual_binding.ty, bindings[0].ty);
    assert_eq!(
        actual_binding.calendar_interval,
        bindings[0].calendar_interval
    );
    assert_eq!(actual_binding.time_policy, bindings[0].time_policy);
    assert_eq!(preparation.generation, 2);
    assert_eq!(preparation.plan_hash, baseline.plan_hash());
    assert_eq!(preparation.outputs, 1);
    assert_eq!(preparation.remaining, 210);
    assert_eq!(preparation.through, Some(210));
    assert_eq!(preparation.allocated_bytes, graph.allocated_bytes());
    let candidate_hash = preparation.plan_hash;
    assert!(graph.activate(1).is_err());
    assert!(graph.activate(0).is_err());
    assert_eq!(graph.last_activation(), None);
    assert_eq!(state(&graph), before);
    assert_eq!(graph.catch_up(0).unwrap(), 210);
    assert_eq!(graph.catch_up(7).unwrap(), 203);
    assert_eq!(graph.preparation().unwrap().remaining, 203);
    assert_eq!(state(&graph), before);

    thread::scope(|scope| {
        let (request, requests) = mpsc::sync_channel::<()>(0);
        let (sender, receiver) = mpsc::sync_channel::<u64>(0);
        scope.spawn(move || {
            for sequence in 211..=240 {
                requests.recv().unwrap();
                sender.send(sequence).unwrap();
            }
        });
        for _ in 211..=240 {
            let remaining = graph.catch_up(3).unwrap();
            request.send(()).unwrap();
            push(&mut graph, receiver.recv().unwrap());
            let context = graph.snapshot().context.unwrap();
            let preparation = graph.preparation().unwrap();
            assert_eq!(preparation.remaining, remaining + 1);
            assert_eq!(preparation.through, Some(context.sequence));
            assert_eq!(preparation.generation, 2);
            assert_eq!(preparation.plan_hash, candidate_hash);
            assert_eq!(context.generation, 1);
            assert_eq!(context.mode, Mode::Live);
            assert_ema(&graph, 200, context.sequence);
            assert!(graph.snapshot().events.is_empty());
        }
    });
    while graph.catch_up(32).unwrap() != 0 {}
    let ready = graph.preparation().unwrap();
    assert_eq!((ready.remaining, ready.through), (0, Some(240)));
    let activated = graph.activate(1).unwrap();
    assert_eq!((activated.previous, activated.generation), (1, 2));
    assert_eq!(activated.through, Some(240));
    assert_eq!(activated.plan_hash, graph.plan_hash());
    assert_eq!(activated.plan_hash, candidate_hash);
    assert!(graph.preparation().is_none());
    assert_eq!(graph.last_activation(), Some(activated));
    assert!(graph.activate(1).is_err());
    assert_eq!(graph.last_activation(), Some(activated));
    assert_ema(&graph, 233, 240);

    replay(&mut baseline, 1..=240);
    assert_same_values_and_cursor(state(&graph), state(&baseline), Mode::Replay);
    push(&mut graph, 241);
    push(&mut baseline, 241);
    assert_eq!(state(&graph), state(&baseline));
    assert_eq!(graph.snapshot().context.unwrap().mode, Mode::Live);

    graph.prepare_rollback(2).unwrap();
    let pending_rollback = graph.preparation().unwrap();
    assert_eq!(pending_rollback.generation, 3);
    assert_eq!(
        (pending_rollback.remaining, pending_rollback.through),
        (241, Some(241))
    );
    let rollback_hash = pending_rollback.plan_hash;
    assert_eq!(graph.last_activation(), Some(activated));
    push(&mut graph, 242);
    assert_eq!(graph.preparation().unwrap().through, Some(242));
    assert_eq!(graph.preparation().unwrap().remaining, 242);
    while graph.catch_up(31).unwrap() != 0 {}
    let rollback = graph.activate(2).unwrap();
    assert_eq!(
        (rollback.previous, rollback.generation, rollback.through),
        (2, 3, Some(242))
    );
    assert_eq!(rollback.plan_hash, graph.plan_hash());
    assert_eq!(rollback.plan_hash, rollback_hash);
    assert!(graph.preparation().is_none());
    assert_eq!(graph.last_activation(), Some(rollback));
    assert!(graph.prepare(2, &second).is_err());
    assert_eq!(graph.last_activation(), Some(rollback));
    let mut rollback_baseline = open(&registry, &bindings, &third, CAPACITY, BUDGET).unwrap();
    replay(&mut rollback_baseline, 1..=242);
    assert_same_values_and_cursor(state(&graph), state(&rollback_baseline), Mode::Replay);
    assert_ema(&graph, 200, 242);
}

#[test]
fn bad_documents_bindings_and_trigger_layout_leave_active_state_untouched() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let first = document(1, 2);
    let mut graph = open(&registry, &bindings, &first, CAPACITY, BUDGET).unwrap();
    replay(&mut graph, 1..=3);
    let before = state(&graph);

    assert!(graph.prepare(1, b"{").is_err());
    assert_eq!(state(&graph), before);
    let mut bad_binding: Json = serde_json::from_slice(&document(2, 3)).unwrap();
    bad_binding["inputs"][0]["id"] = json!("other");
    bad_binding["nodes"][0]["bindings"][0]["source"]["input"] = json!("other");
    assert!(graph
        .prepare(1, &serde_json::to_vec(&bad_binding).unwrap())
        .is_err());
    assert_eq!(state(&graph), before);
    let mut changed_trigger: Json = serde_json::from_slice(&document(2, 3)).unwrap();
    changed_trigger["triggers"][0]["id"] = json!("other");
    changed_trigger["inputs"][0]["trigger"] = json!("other");
    assert!(graph
        .prepare(1, &serde_json::to_vec(&changed_trigger).unwrap())
        .is_err());
    assert_eq!(state(&graph), before);
    assert!(graph.activate(1).is_err());
    assert_eq!(state(&graph), before);

    graph.prepare(1, &document(2, 3)).unwrap();
    assert!(graph.preparation().is_some());
    graph.cancel();
    assert!(graph.preparation().is_none());
    assert_eq!(graph.last_activation(), None);
    assert!(graph.activate(1).is_err());
    assert_eq!(state(&graph), before);
    push(&mut graph, 4);
    assert_eq!(graph.snapshot().context.unwrap().sequence, 4);
}

#[test]
fn input_capacity_is_atomic_and_invalid_input_does_not_consume_it() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let first = document(1, 2);
    let mut graph = open(&registry, &bindings, &first, 2, BUDGET).unwrap();
    let tick = graph.trigger_id("tick").unwrap();
    let initial = state(&graph);
    assert!(graph.push(tick, 1, 1, 1, &[Value::Bool(true)]).is_err());
    assert_eq!(state(&graph), initial);
    push(&mut graph, 1);
    push(&mut graph, 2);
    let full = state(&graph);
    assert!(graph.push(tick, 3, 3, 1, &[Value::I64(10_000)]).is_err());
    assert_eq!(state(&graph), full);
    graph.prepare(1, &document(2, 3)).unwrap();
    while graph.catch_up(1).unwrap() != 0 {}
    let activated = graph.activate(1).unwrap();
    assert_eq!(activated.through, Some(2));
    assert_eq!(graph.snapshot().values, &[Value::Missing]);
    assert!(graph.snapshot().events.is_empty());
}

#[test]
fn reordered_series_bindings_follow_input_names_through_activation() {
    let registry = registry().unwrap();
    let series = series();
    let close = binding(&series);
    let mut other = binding(&series);
    other.input = "other";
    let bindings = [other, close];
    let mut doc: Json = serde_json::from_slice(&document(1, 1)).unwrap();
    let mut second_input = doc["inputs"][0].clone();
    second_input["id"] = json!("other");
    doc["inputs"].as_array_mut().unwrap().push(second_input);
    let mut second_node = doc["nodes"][0].clone();
    second_node["id"] = json!("second");
    second_node["bindings"][0]["source"]["input"] = json!("other");
    doc["nodes"].as_array_mut().unwrap().push(second_node);
    doc["outputs"] = json!([
        {"node": "fast", "port": "ema"},
        {"node": "second", "port": "ema"}
    ]);
    let first = serde_json::to_vec(&doc).unwrap();
    let mut graph = open(&registry, &bindings, &first, 8, BUDGET).unwrap();
    let tick = graph.trigger_id("tick").unwrap();
    graph
        .push(tick, 1, 1, 1, &[Value::I64(100), Value::I64(900)])
        .unwrap();
    assert_eq!(
        graph.snapshot().values,
        &[Value::F64(100.0), Value::F64(900.0)]
    );
    doc["generation"] = json!("2");
    graph
        .prepare(1, &serde_json::to_vec(&doc).unwrap())
        .unwrap();
    let preparation = graph.preparation().unwrap();
    assert_eq!(preparation.outputs, 2);
    assert_eq!(preparation.bindings[0].input, "other");
    assert_eq!(preparation.bindings[1].input, "close");
    assert_eq!((preparation.remaining, preparation.through), (1, Some(1)));
    assert_eq!(graph.catch_up(1).unwrap(), 0);
    let receipt = graph.activate(1).unwrap();
    assert!(graph.preparation().is_none());
    assert_eq!(graph.last_activation(), Some(receipt));
    assert_eq!(
        graph.snapshot().values,
        &[Value::F64(100.0), Value::F64(900.0)]
    );
    graph
        .push(tick, 2, 2, 1, &[Value::I64(200), Value::I64(800)])
        .unwrap();
    assert_eq!(
        graph.snapshot().values,
        &[Value::F64(200.0), Value::F64(800.0)]
    );
}

#[test]
fn exact_owner_and_staged_budget_boundaries() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let first = document(1, 2);
    let next = document(2, 3);
    let mut generous = open(&registry, &bindings, &first, 8, BUDGET).unwrap();
    let initial_bytes = generous.allocated_bytes();
    assert!(initial_bytes > 0);
    assert!(open(&registry, &bindings, &first, 8, initial_bytes - 1).is_err());
    assert!(open(&registry, &bindings, &first, 8, initial_bytes).is_ok());

    generous.prepare(1, &next).unwrap();
    let staged_bytes = generous.allocated_bytes();
    assert!(staged_bytes > initial_bytes);
    let mut below = open(&registry, &bindings, &first, 8, staged_bytes - 1).unwrap();
    let before = state(&below);
    assert!(below.prepare(1, &next).is_err());
    assert_eq!(state(&below), before);
    let mut exact = open(&registry, &bindings, &first, 8, staged_bytes).unwrap();
    exact.prepare(1, &next).unwrap();
    assert_eq!(exact.allocated_bytes(), staged_bytes);
}

fn spread_document(generation: u64, fast: u64, slow: u64) -> Vec<u8> {
    let mut doc: Json = serde_json::from_str(SPREAD).unwrap();
    doc["generation"] = json!(generation.to_string());
    doc["nodes"][0]["parameters"][0]["value"]["int"] = json!(fast.to_string());
    doc["nodes"][1]["parameters"][0]["value"]["int"] = json!(slow.to_string());
    doc["outputs"] = json!([
        {"node": "fast", "port": "ema"},
        {"node": "slow", "port": "ema"},
        {"node": "spread", "port": "spread"}
    ]);
    serde_json::to_vec(&doc).unwrap()
}

fn recorded_push(graph: &mut RecordedGraph<'_>, sequence: u64) {
    let tick = graph.graph().unwrap().trigger_id("tick").unwrap();
    graph
        .push(
            tick,
            sequence,
            sequence as i64,
            1,
            &[Value::I64(10_000 + sequence as i64)],
        )
        .unwrap();
}

#[test]
fn recorded_multi_output_activation_failure_is_atomic_across_reopen() {
    const STREAM: &str = "graph.v1:9:workspace:main";
    for persisted in [false, true] {
        let journal = FailOne::new();
        let registry = registry().unwrap();
        let series = series();
        let bindings = [binding(&series)];
        let first = spread_document(1, 2, 3);
        let second = spread_document(2, 3, 4);
        let third = spread_document(3, 4, 6);
        let initial = || open(&registry, &bindings, &first, CAPACITY, BUDGET).unwrap();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        assert_eq!(journal.cursor(STREAM).unwrap(), 1);
        for sequence in 1..=8 {
            recorded_push(&mut graph, sequence);
            assert_eq!(journal.cursor(STREAM).unwrap(), sequence + 1);
        }
        graph.prepare(1, &second).unwrap();
        while graph.catch_up(3).unwrap() != 0 {}
        assert_eq!(journal.cursor(STREAM).unwrap(), 9);
        let receipt = graph.activate(1).unwrap();
        assert_eq!(journal.cursor(STREAM).unwrap(), 10);
        let before = state(graph.graph().unwrap());
        let tick = graph.graph().unwrap().trigger_id("tick").unwrap();
        assert_eq!(graph.graph().unwrap().last_activation(), Some(receipt));
        graph.prepare(2, &third).unwrap();
        assert!(graph.activate(2).is_err());
        assert_eq!(state(graph.graph().unwrap()), before);
        assert_eq!(graph.graph().unwrap().last_activation(), Some(receipt));
        while graph.catch_up(3).unwrap() != 0 {}
        let candidate = {
            let mut expected = open(&registry, &bindings, &third, CAPACITY, BUDGET).unwrap();
            replay(&mut expected, 1..=8);
            state(&expected)
        };
        assert_eq!(before.3.len(), 3);
        assert!(before.3.iter().zip(&candidate.3).all(|(a, b)| a != b));
        journal.fail_next(persisted);
        assert!(graph.activate(2).is_err());
        assert!(graph.push(tick, 9, 9, 1, &[Value::I64(10_009)]).is_err());
        let visible = graph.graph().unwrap();
        assert_eq!(state(visible), before);
        assert_eq!(visible.last_activation(), Some(receipt));
        assert!(graph.activate(2).is_err());
        assert!(graph.prepare(2, &third).is_err());
        assert!(graph.prepare_rollback(2).is_err());
        assert!(graph.catch_up(1).is_err());
        drop(graph);

        assert_eq!(journal.cursor(STREAM).unwrap(), 10 + u64::from(persisted));
        let recovered = RecordedGraph::open(&journal, initial()).unwrap();
        let active = recovered.graph().unwrap();
        assert!(active.preparation().is_none());
        if persisted {
            assert_same_values_and_cursor(state(active), candidate, Mode::Replay);
            let activation = active.last_activation().unwrap();
            assert_eq!(
                (
                    activation.previous,
                    activation.generation,
                    activation.through
                ),
                (2, 3, Some(8))
            );
        } else {
            assert_same_values_and_cursor(state(active), before, Mode::Replay);
            assert_eq!(active.last_activation(), Some(receipt));
        }
        assert_eq!(journal.cursor(STREAM).unwrap(), 10 + u64::from(persisted));
    }
}

#[test]
fn recorded_input_append_failure_closes_reader_and_writer_until_reopen() {
    const STREAM: &str = "graph.v1:9:workspace:main";
    for persisted in [false, true] {
        let journal = FailOne::new();
        let registry = registry().unwrap();
        let series = series();
        let bindings = [binding(&series)];
        let first = document(1, 2);
        let initial = || open(&registry, &bindings, &first, CAPACITY, BUDGET).unwrap();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        recorded_push(&mut graph, 1);
        let tick = graph.graph().unwrap().trigger_id("tick").unwrap();
        journal.fail_next(persisted);
        assert!(graph.push(tick, 2, 2, 1, &[Value::I64(10_002)]).is_err());
        assert!(graph.graph().is_err());
        assert!(graph.push(tick, 3, 3, 1, &[Value::I64(10_003)]).is_err());
        assert!(graph.prepare(1, &document(2, 3)).is_err());
        assert!(graph.prepare_rollback(1).is_err());
        assert!(graph.catch_up(1).is_err());
        assert!(graph.activate(1).is_err());
        drop(graph);

        let recovered = RecordedGraph::open(&journal, initial()).unwrap();
        let active = recovered.graph().unwrap();
        let through = if persisted { 2 } else { 1 };
        let mut expected = initial();
        replay(&mut expected, 1..=through);
        assert_same_values_and_cursor(state(active), state(&expected), Mode::Replay);
        assert!(active.preparation().is_none());
        assert_eq!(journal.cursor(STREAM).unwrap(), 2 + u64::from(persisted));
    }
}

#[test]
fn recorded_sqlite_reopen_rollback_replays_to_current_cursor_and_binds_seed() {
    use terminal_storage::SqliteJournal;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("graph.sqlite");
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let first = document(1, 2);
    let second = document(2, 3);
    let initial = || open(&registry, &bindings, &first, CAPACITY, BUDGET).unwrap();
    const STREAM: &str = "graph.v1:9:workspace:main";

    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        for sequence in 1..=5 {
            recorded_push(&mut graph, sequence);
        }
        graph.prepare(1, &second).unwrap();
        while graph.catch_up(2).unwrap() != 0 {}
        graph.activate(1).unwrap();
        assert_eq!(journal.cursor(STREAM).unwrap(), 7);
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        let mut expected = open(&registry, &bindings, &second, CAPACITY, BUDGET).unwrap();
        replay(&mut expected, 1..=5);
        assert_same_values_and_cursor(
            state(graph.graph().unwrap()),
            state(&expected),
            Mode::Replay,
        );
        assert_ema(graph.graph().unwrap(), 3, 5);
        for sequence in 6..=8 {
            recorded_push(&mut graph, sequence);
        }
        assert_eq!(
            graph.graph().unwrap().snapshot().context.unwrap().mode,
            Mode::Live
        );
        graph.prepare_rollback(2).unwrap();
        assert_eq!(graph.graph().unwrap().preparation().unwrap().remaining, 8);
        recorded_push(&mut graph, 9);
        assert_eq!(
            graph.graph().unwrap().preparation().unwrap().through,
            Some(9)
        );
        while graph.catch_up(2).unwrap() != 0 {}
        let rollback = graph.activate(2).unwrap();
        assert_eq!(
            (rollback.previous, rollback.generation, rollback.through),
            (2, 3, Some(9))
        );
        assert_ema(graph.graph().unwrap(), 2, 9);
        assert_eq!(journal.cursor(STREAM).unwrap(), 12);
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let wrong = open(&registry, &bindings, &document(1, 4), CAPACITY, BUDGET).unwrap();
        assert!(RecordedGraph::open(&journal, wrong).is_err());
        let mut other_series = series.clone();
        other_series.shape.calendar.as_mut().unwrap().version += 1;
        let other_bindings = [binding(&other_series)];
        let other = open(&registry, &other_bindings, &first, CAPACITY, BUDGET).unwrap();
        assert_eq!(other.plan_hash(), initial().plan_hash());
        assert!(RecordedGraph::open(&journal, other).is_err());
        let recovered = RecordedGraph::open(&journal, initial()).unwrap();
        let active = recovered.graph().unwrap();
        let third = document(3, 2);
        let mut expected = open(&registry, &bindings, &third, CAPACITY, BUDGET).unwrap();
        replay(&mut expected, 1..=9);
        assert_same_values_and_cursor(state(active), state(&expected), Mode::Replay);
        assert_ema(active, 2, 9);
        assert!(active.preparation().is_none());
        assert_eq!(active.last_activation().unwrap().through, Some(9));
        assert_eq!(journal.cursor(STREAM).unwrap(), 12);
    }
}
