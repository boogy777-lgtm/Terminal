#[path = "support/group.rs"]
mod fixture;

use fixture::{binding, series, BUDGET, CAPABILITIES, GROUP};
use serde_json::{json, Value as Json};
use terminal_graph::{BoundIdentity, EmaFactory, Interval, SeriesBinding};
use terminal_runtime::declarative::{registry, BoundGraph, OutputDependencies};

#[test]
fn compiled_outputs_follow_aliases_both_features_and_shuffled_bindings() {
    let registry = registry().unwrap();
    let series = series();
    let bindings: Vec<_> = ["unused", "second", "first"]
        .into_iter()
        .map(|input| SeriesBinding {
            input,
            series: &series,
            ty: EmaFactory::DEFAULT_CLOSE,
            calendar_interval: Some(Interval::Day),
            time_policy: "owner.daily.v1",
        })
        .collect();
    let document = br#"{
      "schema":"terminal.graph.v1", "generation":"1",
      "triggers":[{"id":"bar","kind":"bar_close"}],
      "inputs":[
        {"id":"first","trigger":"bar","type":{"scalar":"i64","unit":{"fixed_price":{"currency":"RUB","scale":4}},"timeframe":{"bars":{"interval":"day","confirmed":true}}}},
        {"id":"second","trigger":"bar","type":{"scalar":"i64","unit":{"fixed_price":{"currency":"RUB","scale":4}},"timeframe":{"bars":{"interval":"day","confirmed":true}}}},
        {"id":"unused","trigger":"bar","type":{"scalar":"i64","unit":{"fixed_price":{"currency":"RUB","scale":4}},"timeframe":{"bars":{"interval":"day","confirmed":true}}}}
      ],
      "nodes":[
        {"id":"a","module":"indicator.ema","version":1,"parameters":[{"name":"period","value":{"int":"2"}}],
         "bindings":[{"port":"close","source":{"input":"first"}}]},
        {"id":"b","module":"indicator.ema","version":1,"parameters":[{"name":"period","value":{"int":"5"}}],
         "bindings":[{"port":"close","source":{"input":"second"}}]},
        {"id":"estimate","module":"model.linear_price","version":1,
         "parameters":[{"name":"weights_left","value":{"value":{"f64":1.0}}},{"name":"weights_right","value":{"value":{"f64":1.0}}},{"name":"bias","value":{"value":{"f64":0.0}}},{"name":"artifact","value":{"text":"fixture"}}],
         "bindings":[{"port":"right","source":{"node":"a","port":"ema"}},{"port":"left","source":{"node":"b","port":"ema"}}]},
        {"id":"loop","module":"graph.delay","version":1,"trigger":"bar",
         "parameters":[{"name":"type","value":{"port":{"scalar":"i64","unit":{"fixed_price":{"currency":"RUB","scale":4}},"timeframe":{"bars":{"interval":"day","confirmed":true}}}}},{"name":"initial","value":{"value":{"i64":"0"}}}],
         "bindings":[{"port":"next","source":{"node":"loop","port":"previous"}}]},
        {"id":"feedback","module":"graph.delay","version":1,"trigger":"bar",
         "parameters":[{"name":"type","value":{"port":{"scalar":"f64","unit":{"fixed_price":{"currency":"RUB","scale":4}},"timeframe":{"bars":{"interval":"day","confirmed":true}}}}},{"name":"initial","value":{"value":{"f64":0.0}}}],
         "bindings":[{"port":"next","source":{"node":"recurrent","port":"estimate"}}]},
        {"id":"recurrent","module":"model.linear_price","version":1,
         "parameters":[{"name":"weights_left","value":{"value":{"f64":1.0}}},{"name":"weights_right","value":{"value":{"f64":1.0}}},{"name":"bias","value":{"value":{"f64":0.0}}},{"name":"artifact","value":{"text":"fixture"}}],
         "bindings":[{"port":"left","source":{"node":"feedback","port":"previous"}},{"port":"right","source":{"node":"b","port":"ema"}}]}
      ],
      "outputs":[
        {"node":"a","port":"ema"},{"node":"a","port":"ema"},
        {"node":"estimate","port":"estimate"},{"node":"b","port":"ema"},
        {"input":"second"},{"node":"loop","port":"previous"},{"node":"feedback","port":"previous"}
      ]
    }"#;
    let graph = BoundGraph::open(
        &registry,
        BoundIdentity {
            namespace: "demo",
            instance: "dependencies",
        },
        &bindings,
        &["model.linear"],
        document,
        32,
        BUDGET,
    )
    .unwrap();
    let deps = graph.output_dependencies().unwrap();
    assert_eq!(deps.len(), graph.snapshot().values.len());
    assert_eq!(
        deps,
        vec![
            OutputDependencies {
                inputs: vec!["first"],
                warmup_events: 2
            },
            OutputDependencies {
                inputs: vec!["first"],
                warmup_events: 2
            },
            OutputDependencies {
                inputs: vec!["first", "second"],
                warmup_events: 5
            },
            OutputDependencies {
                inputs: vec!["second"],
                warmup_events: 5
            },
            OutputDependencies {
                inputs: vec!["second"],
                warmup_events: 0
            },
            OutputDependencies {
                inputs: vec![],
                warmup_events: 0
            },
            OutputDependencies {
                inputs: vec!["second"],
                warmup_events: 5
            },
        ]
    );
}

#[test]
fn group_context_and_model_use_their_actual_producers() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [
        binding(&series),
        SeriesBinding {
            input: "demo.other.daily",
            ..binding(&series)
        },
    ];
    let mut document: Json = serde_json::from_slice(GROUP).unwrap();
    document["configuration"]["instances"][1]["series_ref"] = json!("demo.other.daily");
    document["models"][0]["series"] = json!("demo.other.daily");
    document["models"][0]["input_contract"]["features"][1]["producer"]["input"]["series"] =
        json!("demo.other.daily");
    let hash = terminal_config::content_hash(&document["models"][0]).unwrap();
    document["configuration"]["lockfile"]["models"]["fair@3.0.0"] = json!(hash);
    let document = serde_json::to_vec(&document).unwrap();
    let graph = BoundGraph::open(
        &registry,
        BoundIdentity {
            namespace: "demo",
            instance: "desk",
        },
        &bindings,
        CAPABILITIES,
        &document,
        32,
        BUDGET,
    )
    .unwrap();
    let deps = graph.output_dependencies().unwrap();
    assert_eq!(
        fixture::output(&graph, "follower", "estimate"),
        terminal_graph::Value::Missing
    );
    let index = |member: &str, name: &str| {
        graph
            .group()
            .unwrap()
            .members
            .iter()
            .flat_map(|m| m.outputs.iter().map(|o| (m.id.as_ref(), o.as_ref())))
            .position(|pair| pair == (member, name))
            .unwrap()
    };
    assert_eq!(deps.len(), graph.snapshot().values.len());
    assert_eq!(
        deps[index("follower", "context.peer")],
        OutputDependencies {
            inputs: vec!["demo.sber.daily"],
            warmup_events: 0,
        }
    );
    assert_eq!(
        deps[index("follower", "estimate")],
        OutputDependencies {
            inputs: vec!["demo.other.daily", "demo.sber.daily"],
            warmup_events: 3,
        }
    );
}
