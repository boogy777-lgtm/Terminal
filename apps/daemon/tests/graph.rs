//! Process-level JSON graph contract; no network or persistent store is needed.
use serde_json::{json, Value};
use std::fs;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const POSITION: &str = include_str!("../../../instances/graphs/position.json");
const POSITION_EVENTS: &str = include_str!("../../../instances/graphs/position.events.json");
const SPREAD: &str = include_str!("../../../instances/graphs/spread.json");

fn run(config: &[u8], events: Option<&[u8]>) -> Output {
    let dir = TempDir::new().unwrap();
    let config_path = dir.path().join("graph.json");
    fs::write(&config_path, config).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"));
    command
        .arg("graph")
        .arg("--config")
        .arg(config_path)
        .stdin(Stdio::null());
    if let Some(events) = events {
        let events_path = dir.path().join("events.json");
        fs::write(&events_path, events).unwrap();
        command.arg("--events").arg(events_path);
    }
    command.output().expect("launch terminal-daemon graph")
}

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn success(config: &Value, events: Option<&Value>) -> Value {
    let event_bytes = events.map(bytes);
    let output = run(&bytes(config), event_bytes.as_deref());
    assert!(
        output.status.success(),
        "graph failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // from_slice rejects a second JSON result and any non-whitespace suffix.
    let result: Value = serde_json::from_slice(&output.stdout).expect("one JSON result");
    assert_eq!(result["schema"], "terminal.graph.result.v1");
    let hash = result["plan_hash"].as_str().expect("hex plan hash");
    assert!(!hash.is_empty() && hash.bytes().all(|c| c.is_ascii_hexdigit()));
    result
}

fn rejected(config: &[u8], events: Option<&[u8]>) -> String {
    let output = run(config, events);
    assert!(!output.status.success(), "unexpected success");
    assert!(output.stdout.is_empty(), "failure leaked partial stdout");
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!error.trim().is_empty(), "failure must be diagnosable");
    error
}

fn ema() -> Value {
    json!({
        "schema": "terminal.graph.v1",
        "generation": "1",
        "triggers": [{"id": "tick", "kind": "bar_close"}],
        "inputs": [{
            "id": "close", "trigger": "tick",
            "type": {"scalar": "i64", "unit": {"fixed_price": {"currency": "RUB", "scale": 4}},
                     "timeframe": {"bars": {"interval": "day", "confirmed": true}}}
        }],
        "nodes": [
            {"id": "ema", "module": "indicator.ema", "version": 1,
             "parameters": [{"name": "period", "value": {"int": "2"}}],
             "bindings": [{"port": "close", "source": {"input": "close"}}]},
            {"id": "fast", "module": "indicator.ema", "version": 1,
             "parameters": [{"name": "period", "value": {"int": "1"}}],
             "bindings": [{"port": "close", "source": {"input": "close"}}]}
        ],
        "outputs": [{"node": "ema", "port": "ema"}]
    })
}

fn ema_events() -> Value {
    json!([
        {"trigger": "tick", "sequence": "1", "time": "100", "revision": "1", "values": [{"i64": "100"}]},
        {"trigger": "tick", "sequence": "2", "time": "200", "revision": "1", "values": [{"i64": "200"}]}
    ])
}

#[test]
fn positioning_factory_delay_example_and_instant_cycle() {
    let mut graph: Value = serde_json::from_str(POSITION).unwrap();
    let events: Value = serde_json::from_str(POSITION_EVENTS).unwrap();
    let initial = success(&graph, Some(&json!([events[0].clone()])));
    assert_eq!(initial["steps"], 1);
    assert_eq!(initial["sequence"], "1");
    let expected = json!([{"i64": "3"}, {"i64": "5"}, {"bool": false}]);
    assert_eq!(initial["values"], expected);
    let result = success(&graph, Some(&events));
    assert_eq!(result["generation"], "1");
    assert_eq!(result["steps"], 2);
    assert_eq!(result["sequence"], "2");
    let expected = json!([{"i64": "-9"}, {"i64": "-12"}, {"bool": false}]);
    assert_eq!(result["values"], expected);
    graph["nodes"][1]["parameters"][1]["value"] = json!({"value": "missing"});
    rejected(&bytes(&graph), None);
    let mut cycle = graph;
    cycle["nodes"][0]["bindings"][5]["source"] = json!({"node": "metrics", "port": "net"});
    cycle["nodes"].as_array_mut().unwrap().remove(1);
    let error = rejected(&bytes(&cycle), None).to_lowercase();
    assert!(error.contains("cycle"), "cycle diagnostic: {error}");
}

#[test]
fn positioning_count_ema_matches_ferrochart_and_restarts_at_gaps() {
    let mut graph: Value = serde_json::from_str(POSITION).unwrap();
    let count_type = graph["inputs"][0]["type"].clone();
    let ema = json!({
        "id":"net_ema", "module":"indicator.ema", "version":1, "trigger":"position",
        "parameters":[
            {"name":"period", "value":{"int":"2"}},
            {"name":"close_type", "value":{"port":count_type}}
        ],
        "bindings":[
            {"port":"close", "source":{"node":"metrics", "port":"net"}},
            {"port":"gap_before", "source":{"node":"metrics", "port":"gap_before"}}
        ]
    });
    graph["nodes"].as_array_mut().unwrap().push(ema);
    graph["outputs"] = json!([{"node":"net_ema", "port":"ema"}]);
    let steps = [terminal_chart::Step {
        name: "ema".into(),
        input: None,
        period: Some(2),
    }];
    let mut events = Vec::new();
    let mut run = Vec::new();
    for (i, (net, gap)) in [(-1, false), (1, false), (-6, true), (-2, false), (2, false)]
        .into_iter()
        .enumerate()
    {
        let time = (i as i64 + 1) * 100;
        if gap {
            run.clear();
        }
        run.push((time, net));
        events.push(json!({
            "trigger":"position", "sequence":(i+1).to_string(), "time":time.to_string(), "revision":"1",
            "values":[{"i64":net.to_string()}, {"i64":"20"}, {"i64":(net-20).to_string()},
                      {"i64":"1"}, {"i64":"1"}, {"i64":(time-100).to_string()}, {"bool":gap}]
        }));
        let expected = terminal_chart::study_counts(&steps, run.iter().copied()).unwrap();
        let actual = success(&graph, Some(&json!(events)));
        let value = expected.outputs[0].values.last().unwrap();
        assert_eq!(
            actual["values"],
            json!([value.map_or(json!("missing"), |v| json!({"f64":v}))])
        );
    }

    graph["nodes"][2]["bindings"].as_array_mut().unwrap().pop();
    rejected(&bytes(&graph), None);
}

#[test]
fn ema_warmup_and_document_changes_without_rebuild() {
    let mut graph = ema();
    let events = ema_events();
    let empty = json!([]);
    for events in [None, Some(&empty)] {
        let result = success(&graph, events);
        assert_eq!(result["steps"], 0);
        assert!(result["sequence"].is_null());
        assert_eq!(result["values"], json!([]));
    }
    let first = success(&graph, Some(&json!([events[0].clone()])));
    assert_eq!(first["values"], json!(["missing"]));
    let baseline = success(&graph, Some(&events));
    assert_eq!(baseline["steps"], 2);
    assert_eq!(baseline["sequence"], "2");
    assert_eq!(baseline["values"], json!([{"f64": 150.0}]));
    assert_eq!(baseline["plan_hash"], success(&graph, None)["plan_hash"]);
    assert_eq!(baseline["plan_hash"], first["plan_hash"]);
    graph["generation"] = json!("2");
    let generation = success(&graph, Some(&events));
    assert_eq!(generation["generation"], "2");
    assert_eq!(generation["plan_hash"], baseline["plan_hash"]);
    graph["nodes"][0]["parameters"][0]["value"]["int"] = json!("3");
    let period = success(&graph, Some(&events));
    assert_eq!(period["values"], json!(["missing"]));
    assert_ne!(period["plan_hash"], generation["plan_hash"]);
    graph["outputs"][0]["node"] = json!("fast");
    let output = success(&graph, Some(&events));
    assert_eq!(output["values"], json!([{"f64": 200.0}]));
    assert_ne!(output["plan_hash"], period["plan_hash"]);
}

#[test]
fn downstream_ema_spread_warmup_binding_order_and_bad_scalar() {
    let graph: Value = serde_json::from_str(SPREAD).unwrap();
    let mut events: Vec<Value> = (1..=50)
        .map(|n| {
            json!({
                "trigger": "tick", "sequence": n.to_string(), "time": n.to_string(),
                "revision": "1", "values": [{"i64": if n == 50 { "11100" } else { "10000" }}]
            })
        })
        .collect();
    let warmup = success(&graph, Some(&json!(&events[..49])));
    assert_eq!(warmup["steps"], 49);
    assert_eq!(warmup["values"], json!(["missing"]));

    // At step 50: EMA21 = 10000 + 1100*(2/22) = 10100;
    // EMA50 = (49*10000 + 11100)/50 = 10022. Width = 78.
    let result = success(&graph, Some(&json!(events)));
    assert_eq!(result["steps"], 50);
    assert_eq!(result["sequence"], "50");
    let width = result["values"][0]["f64"].as_f64().unwrap();
    assert!((width - 78.0).abs() < 1e-9, "spread: {width}");

    let mut reversed = graph.clone();
    reversed["nodes"][2]["bindings"]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert_eq!(
        success(&reversed, Some(&json!(events)))["values"],
        result["values"]
    );

    events[49]["values"][0] = json!({"bool": false});
    rejected(&bytes(&graph), Some(&bytes(&json!(events))));
}

#[test]
fn rejects_invalid_graph_versions_types_shapes_and_capabilities() {
    let valid = ema();
    for (pointer, value) in [
        ("/schema", json!("terminal.graph.v2")),
        ("/nodes/0/version", json!(999)),
        ("/inputs/0/type/scalar", json!("bool")),
        (
            "/nodes/0/bindings/0/source",
            json!({"input":"close","node":"ema","port":"ema"}),
        ),
        ("/nodes/0/parameters/0/value", json!({"int":"2","text":"2"})),
    ] {
        let mut graph = valid.clone();
        *graph.pointer_mut(pointer).unwrap() = value;
        rejected(&bytes(&graph), None);
    }
    for (pointer, value) in [("", json!(["network"])), ("/nodes/0", json!([]))] {
        let mut graph = valid.clone();
        let object = graph.pointer_mut(pointer).unwrap().as_object_mut().unwrap();
        object.insert("capabilities".into(), value);
        rejected(&bytes(&graph), None);
    }
    let duplicate = String::from_utf8(bytes(&valid)).unwrap().replace(
        "\"generation\":\"1\"",
        "\"generation\":\"1\",\"generation\":\"2\"",
    );
    rejected(duplicate.as_bytes(), None);
    rejected(br#"["terminal.graph.v1","1",[],[],[],[]]"#, None);
}

#[test]
fn rejects_bad_events_and_never_emits_partial_results() {
    let graph = ema();
    let valid = ema_events();
    for (pointer, value) in [
        ("/1/sequence", json!("1")),
        ("/1/values/0", json!({"bool": false})),
        ("/1/values", json!([])),
        ("/1/values/0", json!({"i64": "200", "bool": false})),
    ] {
        let mut events = valid.clone();
        *events.pointer_mut(pointer).unwrap() = value;
        rejected(&bytes(&graph), Some(&bytes(&events)));
    }
    let duplicate = String::from_utf8(bytes(&valid)).unwrap().replacen(
        "\"sequence\":\"2\"",
        "\"sequence\":\"2\",\"sequence\":\"3\"",
        1,
    );
    rejected(&bytes(&graph), Some(duplicate.as_bytes()));
    rejected(
        &bytes(&graph),
        Some(br#"[["tick","1","100","1",[{"i64":"100"}]]]"#),
    );
    let position: Value = serde_json::from_str(POSITION).unwrap();
    let mut events: Value = serde_json::from_str(POSITION_EVENTS).unwrap();
    events[1]["values"].as_array_mut().unwrap().swap(0, 6);
    rejected(&bytes(&position), Some(&bytes(&events)));
}

#[test]
fn streaming_limits_trailing_data_and_late_error() {
    let graph = ema();
    let mut events: Vec<Value> = (1..=4096)
        .map(|n| {
            json!({
                "trigger": "tick", "sequence": n.to_string(), "time": n.to_string(),
                "revision": "1", "values": [{"i64": "100"}]
            })
        })
        .collect();
    let result = success(&graph, Some(&json!(events)));
    assert_eq!(result["steps"], 4096);
    assert_eq!(result["sequence"], "4096");
    assert_eq!(result["values"], json!([{"f64": 100.0}]));
    let mut late = events.clone();
    late[4095]["sequence"] = json!("4095");
    rejected(&bytes(&graph), Some(&bytes(&json!(late))));
    let mut next = events[4095].clone();
    next["sequence"] = json!("4097");
    next["time"] = json!("4097");
    events.push(next);
    rejected(&bytes(&graph), Some(&bytes(&json!(events))));
    for suffix in [b" x".as_slice(), b" {}".as_slice()] {
        let mut config = bytes(&graph);
        config.extend_from_slice(suffix);
        rejected(&config, None);
        let mut events = bytes(&ema_events());
        events.extend_from_slice(suffix);
        rejected(&bytes(&graph), Some(&events));
    }
}

#[test]
fn canonical_64_bit_strings_and_max_sequence() {
    let graph = ema();
    let mut events = json!([ema_events()[0].clone()]);
    events[0]["sequence"] = json!("18446744073709551615");
    let result = success(&graph, Some(&events));
    assert_eq!(result["sequence"], "18446744073709551615");
    assert_eq!(result["steps"], 1);
    for bad in [
        json!(1),
        json!("01"),
        json!("+1"),
        json!("18446744073709551616"),
    ] {
        let mut invalid = graph.clone();
        invalid["generation"] = bad.clone();
        rejected(&bytes(&invalid), None);
        let mut invalid_events = ema_events();
        invalid_events[0]["sequence"] = bad;
        rejected(&bytes(&graph), Some(&bytes(&invalid_events)));
    }
    for bad in [
        json!(2),
        json!("02"),
        json!("+2"),
        json!("-0"),
        json!("9223372036854775808"),
    ] {
        let mut invalid = graph.clone();
        invalid["nodes"][0]["parameters"][0]["value"]["int"] = bad.clone();
        rejected(&bytes(&invalid), None);
        let mut invalid_events = ema_events();
        invalid_events[0]["values"][0]["i64"] = bad.clone();
        rejected(&bytes(&graph), Some(&bytes(&invalid_events)));
        invalid_events[0]["values"][0]["i64"] = json!("100");
        invalid_events[0]["time"] = bad;
        rejected(&bytes(&graph), Some(&bytes(&invalid_events)));
    }
    let mut invalid_events = ema_events();
    invalid_events[0]["revision"] = json!(1);
    rejected(&bytes(&graph), Some(&bytes(&invalid_events)));
    invalid_events[0]["revision"] = json!("01");
    rejected(&bytes(&graph), Some(&bytes(&invalid_events)));
}

#[test]
fn rejects_oversized_documents_and_events_before_stdout() {
    let graph = bytes(&ema());
    let mut oversized_graph = graph.clone();
    oversized_graph.resize(64 * 1024 + 1, b' ');
    rejected(&oversized_graph, None);
    let mut oversized_events = bytes(&ema_events());
    oversized_events.resize(1024 * 1024 + 1, b' ');
    rejected(&graph, Some(&oversized_events));
}
