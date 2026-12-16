//! Six-clock activation consistency with real delay nodes.
//! Repro: cargo test --offline --locked -p terminal-runtime --test declarative_clocks
use serde_json::{json, Value as Json};
use terminal_domain::identity::{
    Adjustment, Label, PriceUnit, QuantityUnit, Resolution, SeriesId, Versioned,
};
use terminal_graph::{
    BoundIdentity, Mode, PortType, Scalar, SeriesBinding, Timeframe, Unit, Value,
};
use terminal_runtime::declarative::{registry, BoundGraph};

const CLOCKS: [(&str, &str, [&str; 2]); 6] = [
    ("alpha", "bar_close", ["a0", "a1"]),
    ("beta", "quote", ["b0", "b1"]),
    ("gamma", "news", ["c0", "c1"]),
    ("delta", "calendar", ["d0", "d1"]),
    ("epsilon", "timer", ["e0", "e1"]),
    ("zeta", "research", ["f0", "f1"]),
];
const COUNT: PortType = PortType {
    scalar: Scalar::I64,
    unit: Unit::Count,
    timeframe: Timeframe::Event,
};

fn document(generation: u64) -> Json {
    let ty = json!({"scalar": "i64", "unit": "count", "timeframe": "event"});
    let mut triggers = Vec::new();
    let mut inputs = Vec::new();
    let mut nodes = Vec::new();
    let mut outputs = Vec::new();
    for (clock, kind, names) in CLOCKS {
        triggers.push(json!({"id": clock, "kind": kind}));
        for name in names {
            inputs.push(json!({"id": name, "trigger": clock, "type": ty}));
            nodes.push(json!({
                "id": format!("delay_{name}"), "module": "graph.delay", "version": 1,
                "trigger": clock,
                "parameters": [
                    {"name": "type", "value": {"port": ty}},
                    {"name": "initial", "value": {"value": {"i64": "-1"}}}
                ],
                "bindings": [{"port": "next", "source": {"input": name}}]
            }));
        }
        let [a, b] = names;
        if generation == 1 {
            outputs.extend([
                json!({"input": a}),
                json!({"input": b}),
                json!({"node": format!("delay_{a}"), "port": "previous"}),
                json!({"node": format!("delay_{b}"), "port": "previous"}),
            ]);
        } else {
            outputs.extend([
                json!({"node": format!("delay_{b}"), "port": "previous"}),
                json!({"node": format!("delay_{a}"), "port": "previous"}),
                json!({"input": b}),
                json!({"input": a}),
            ]);
        }
    }
    json!({
        "schema": "terminal.graph.v1", "generation": generation.to_string(),
        "triggers": triggers, "inputs": inputs, "nodes": nodes, "outputs": outputs
    })
}

fn series(name: &str) -> SeriesId {
    let mut series = SeriesId::stock("venue", "board", name, "provider").unwrap();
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

// Independent reference: each delay publishes its captured previous input,
// then captures the current one. Other clocks retain their committed values.
struct Expected {
    input: [[Value; 2]; 6],
    captured: [[Value; 2]; 6],
    delay: [[Value; 2]; 6],
}

impl Expected {
    fn new() -> Self {
        Self {
            input: [[Value::Missing; 2]; 6],
            captured: [[Value::I64(-1); 2]; 6],
            delay: [[Value::I64(-1); 2]; 6],
        }
    }

    fn step(&mut self, clock: usize, values: [Value; 2]) {
        self.input[clock] = values;
        self.delay[clock] = self.captured[clock];
        self.captured[clock] = values;
    }

    fn outputs(&self, generation: u64) -> Vec<Value> {
        (0..CLOCKS.len())
            .flat_map(|i| {
                let [a, b] = self.input[i];
                let [da, db] = self.delay[i];
                if generation == 1 {
                    [a, b, da, db]
                } else {
                    [db, da, b, a]
                }
            })
            .collect()
    }
}

fn assert_snapshot(
    graph: &BoundGraph<'_>,
    expected: &Expected,
    generation: u64,
    sequence: u64,
    mode: Mode,
) {
    assert_eq!(graph.generation(), generation);
    let snapshot = graph.snapshot();
    assert_eq!(
        snapshot.values,
        expected.outputs(generation),
        "sequence {sequence}"
    );
    assert!(snapshot.events.is_empty());
    let context = snapshot.context.unwrap();
    assert_eq!(
        (
            context.generation,
            context.sequence,
            context.time,
            context.revision,
            context.mode
        ),
        (generation, sequence, sequence as i64 * 10, 7, mode)
    );
}

fn step(graph: &mut BoundGraph<'_>, expected: &mut Expected, sequence: u64, generation: u64) {
    let clock = (sequence as usize - 1) % CLOCKS.len();
    let values = [
        Value::I64(sequence as i64 * 100 + 1),
        Value::I64(sequence as i64 * 100 + 2),
    ];
    let trigger = graph.trigger_id(CLOCKS[clock].0).unwrap();
    graph
        .push(trigger, sequence, sequence as i64 * 10, 7, &values)
        .unwrap();
    expected.step(clock, values);
    assert_snapshot(graph, expected, generation, sequence, Mode::Live);
}

#[test]
fn six_clocks_reject_stale_publication_and_switch_as_one_generation() {
    let registry = registry().unwrap();
    let names: Vec<_> = CLOCKS
        .iter()
        .flat_map(|(_, _, names)| names.iter().copied())
        .collect();
    let series: Vec<_> = names.iter().map(|name| series(name)).collect();
    // Deliberately reverse the bindings; push values remain in document order.
    let bindings: Vec<_> = names
        .iter()
        .zip(&series)
        .rev()
        .map(|(&input, series)| SeriesBinding {
            input,
            series,
            ty: COUNT,
            calendar_interval: None,
            time_policy: "event/v1",
        })
        .collect();
    let owner = BoundIdentity {
        namespace: "test",
        instance: "six-clocks",
    };
    let first = serde_json::to_vec(&document(1)).unwrap();
    let candidate = document(2);
    let second = serde_json::to_vec(&candidate).unwrap();
    let mut graph = BoundGraph::open(
        &registry,
        owner,
        &bindings,
        &[],
        &first,
        64,
        8 * 1024 * 1024,
    )
    .unwrap();
    let mut expected = Expected::new();
    for sequence in 1..=12 {
        step(&mut graph, &mut expected, sequence, 1);
    }

    // Both alternatives are independently valid graphs, but incompatible
    // with retained history: clock identity includes both name and kind.
    let mut changed_kind = candidate.clone();
    changed_kind["triggers"][0]["kind"] = json!("quote");
    let mut renamed = candidate.clone();
    renamed["triggers"][0]["id"] = json!("renamed");
    for input in renamed["inputs"].as_array_mut().unwrap().iter_mut().take(2) {
        input["trigger"] = json!("renamed");
    }
    for node in renamed["nodes"].as_array_mut().unwrap().iter_mut().take(2) {
        node["trigger"] = json!("renamed");
    }
    for incompatible in [changed_kind, renamed] {
        let bytes = serde_json::to_vec(&incompatible).unwrap();
        BoundGraph::open(
            &registry,
            owner,
            &bindings,
            &[],
            &bytes,
            64,
            8 * 1024 * 1024,
        )
        .unwrap();
        assert!(graph.prepare(1, &bytes).is_err());
        assert_snapshot(&graph, &expected, 1, 12, Mode::Live);
    }

    graph.prepare(1, &second).unwrap();
    for sequence in 13..=18 {
        assert!(graph.catch_up(1).unwrap() > 0);
        step(&mut graph, &mut expected, sequence, 1);
    }
    assert_eq!(graph.catch_up(64).unwrap(), 0);
    // Catch-up was complete, but ingress advanced the active boundary again.
    let stale_candidate_values = expected.outputs(2);
    step(&mut graph, &mut expected, 19, 1);
    let active = expected.outputs(1);
    assert!(active
        .iter()
        .zip(&stale_candidate_values)
        .all(|(a, b)| a != b));
    assert!(graph.activate(1).is_err());
    assert!(graph.activate(0).is_err());
    assert_snapshot(&graph, &expected, 1, 19, Mode::Live);
    assert_eq!(graph.catch_up(64).unwrap(), 0);
    let activation = graph.activate(1).unwrap();
    assert_eq!((activation.generation, activation.through), (2, Some(19)));
    assert_snapshot(&graph, &expected, 2, 19, Mode::Replay);
    for sequence in 20..=25 {
        step(&mut graph, &mut expected, sequence, 2);
    }
}

#[test]
fn recorded_numeric_inputs_retain_bits_and_boundaries_across_reopen() {
    use terminal_application::journal::Journal;
    use terminal_runtime::declarative::RecordedGraph;
    use terminal_storage::memory::MemoryJournal;

    let registry = registry().unwrap();
    let float_series = series("float");
    let integer_series = series("integer");
    let float_type = PortType {
        scalar: Scalar::F64,
        ..COUNT
    };
    let bindings = [
        SeriesBinding {
            input: "float",
            series: &float_series,
            ty: float_type,
            calendar_interval: None,
            time_policy: "event/v1",
        },
        SeriesBinding {
            input: "integer",
            series: &integer_series,
            ty: COUNT,
            calendar_interval: None,
            time_policy: "event/v1",
        },
    ];
    let doc = serde_json::to_vec(&json!({
        "schema": "terminal.graph.v1", "generation": "1",
        "triggers": [{"id": "tick", "kind": "quote"}],
        "inputs": [
            {"id": "float", "trigger": "tick",
             "type": {"scalar": "f64", "unit": "count", "timeframe": "event"}},
            {"id": "integer", "trigger": "tick",
             "type": {"scalar": "i64", "unit": "count", "timeframe": "event"}}
        ],
        "nodes": [],
        "outputs": [{"input": "float"}, {"input": "integer"}]
    }))
    .unwrap();
    let initial = || {
        BoundGraph::open(
            &registry,
            BoundIdentity {
                namespace: "test",
                instance: "numeric-replay",
            },
            &bindings,
            &[],
            &doc,
            64,
            8 * 1024 * 1024,
        )
        .unwrap()
    };
    let journal = MemoryJournal::default();
    let values = [
        2778.626452916069,
        0.8455124082255701,
        1.2345678901234567,
        1000000000000000.1,
        f64::MIN_POSITIVE,
        f64::MAX,
        f64::from_bits(1),
        -0.0,
    ];
    let mut recorded = RecordedGraph::open(&journal, initial()).unwrap();
    for (index, value) in values.into_iter().enumerate() {
        let sequence = if index == values.len() - 1 {
            u64::MAX
        } else {
            (1_u64 << 53) + 1 + index as u64
        };
        let time = i64::MIN + index as i64;
        let trigger = recorded.graph().unwrap().trigger_id("tick").unwrap();
        recorded
            .push(
                trigger,
                sequence,
                time,
                u64::MAX,
                &[Value::F64(value), Value::I64(i64::MIN)],
            )
            .unwrap();
        drop(recorded);
        recorded = RecordedGraph::open(&journal, initial()).unwrap();
        let snapshot = recorded.graph().unwrap().snapshot();
        match snapshot.values {
            [Value::F64(actual), Value::I64(integer)] => {
                assert_eq!(actual.to_bits(), value.to_bits(), "sequence {sequence}");
                assert_eq!(*integer, i64::MIN);
            }
            other => panic!("unexpected replayed values: {other:?}"),
        }
        let context = snapshot.context.unwrap();
        assert_eq!(
            (
                context.sequence,
                context.time,
                context.revision,
                context.mode
            ),
            (sequence, time, u64::MAX, Mode::Replay)
        );
    }

    // Whitespace leaves the JSON semantically equivalent but not canonical.
    let stream = "graph.v1:4:test:numeric-replay";
    let mut records = journal.read(stream, 0, 64).unwrap();
    records.last_mut().unwrap().payload.push(b' ');
    let corrupt = MemoryJournal::default();
    corrupt.append(stream, &records).unwrap();
    assert!(RecordedGraph::open(&corrupt, initial()).is_err());
}
