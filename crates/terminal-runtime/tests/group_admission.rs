#[path = "support/group.rs"]
mod fixture;

use fixture::{binding, output, series, BUDGET, CAPABILITIES, GROUP};
use serde_json::{json, Value as Json};
use terminal_domain::identity::Label;
use terminal_graph::{
    Admission, BoundIdentity, Event, Registry, SeriesBinding, StepContext, Value,
};
use terminal_runtime::declarative::{registry, BoundGraph};
use terminal_runtime::Error;

const CAPACITY: usize = 32;

fn open<'a>(
    registry: &'a Registry,
    bindings: &'a [SeriesBinding<'a>],
    capabilities: &'a [&'a str],
    document: &[u8],
    budget: usize,
) -> Result<BoundGraph<'a>, Error> {
    BoundGraph::open(
        registry,
        BoundIdentity {
            namespace: "demo",
            instance: "desk",
        },
        bindings,
        capabilities,
        document,
        CAPACITY,
        budget,
    )
}

fn candidate() -> Json {
    let mut doc: Json = serde_json::from_slice(GROUP).unwrap();
    doc["generation"] = json!("2");
    for member in doc["configuration"]["instances"].as_array_mut().unwrap() {
        member["revision"] = json!(2);
    }
    doc["anchors"][0]["to"] = json!("4");
    doc["configuration"]["instances"][1]["model_refs"] = json!(["fair@6.0.0"]);
    doc["models"][0]["reference"] = json!("fair@6.0.0");
    doc["models"][0]["input_contract"]["features"][0]["producer"]["to"] = json!("4");
    let hash = terminal_config::content_hash(&doc["models"][0]).unwrap();
    doc["configuration"]["lockfile"]["models"] = json!({"fair@6.0.0": hash});
    doc
}

fn bytes(doc: &Json) -> Vec<u8> {
    serde_json::to_vec(doc).unwrap()
}

// Re-pin intentionally changed assets so semantic checks, rather than pin checks, reject them.
fn repin(doc: &mut Json, kind: &str) {
    let asset = &doc[kind][0];
    let reference = asset["reference"].as_str().unwrap().to_owned();
    let hash = terminal_config::content_hash(asset).unwrap();
    doc["configuration"]["lockfile"][kind][reference] = json!(hash);
}

fn push(graph: &mut BoundGraph<'_>, sequence: u64) {
    let bar = graph.trigger_id("bar").unwrap();
    graph
        .push(
            bar,
            sequence,
            sequence as i64,
            1,
            &[Value::I64(10_000 + sequence as i64)],
        )
        .unwrap();
}

type State = (
    u64,
    u64,
    Option<StepContext>,
    Vec<Value>,
    Vec<Event>,
    String,
);

fn state(graph: &BoundGraph<'_>) -> State {
    let snapshot = graph.snapshot();
    (
        graph.generation(),
        graph.plan_hash(),
        snapshot.context,
        snapshot.values.to_vec(),
        snapshot.events.to_vec(),
        format!("{:?}", graph.group().unwrap()),
    )
}

#[test]
fn denied_candidates_are_atomic_and_active_owner_keeps_processing() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let mut graph = open(&registry, &bindings, CAPABILITIES, GROUP, BUDGET).unwrap();
    let mut baseline = open(&registry, &bindings, CAPABILITIES, GROUP, BUDGET).unwrap();
    for sequence in 1..=4 {
        push(&mut graph, sequence);
        push(&mut baseline, sequence);
    }

    type Rejection = (&'static str, fn(&mut Json));
    let cases: &[Rejection] = &[
        ("ui only", |d| {
            d["anchors"][0]["to"] = json!("3");
            d["configuration"]["instances"][0]["ui_revision"] = json!(7);
            let original: Json = serde_json::from_slice(GROUP).unwrap();
            d["models"] = original["models"].clone();
            d["configuration"]["instances"][1]["model_refs"] =
                original["configuration"]["instances"][1]["model_refs"].clone();
            d["configuration"]["lockfile"]["models"] =
                original["configuration"]["lockfile"]["models"].clone();
        }),
        ("owner", |d| d["owner"] = json!("other")),
        ("namespace", |d| {
            d["configuration"]["instances"][0]["namespace"] = json!("other")
        }),
        ("series", |d| {
            d["configuration"]["instances"][0]["series_ref"] = json!("other.series")
        }),
        ("instrument", |d| {
            d["configuration"]["instances"][0]["instrument"] = json!("GAZP")
        }),
        ("calendar", |d| {
            d["configuration"]["instances"][0]["calendar"] = json!("other")
        }),
        ("stale member", |d| {
            d["configuration"]["instances"][1]["revision"] = json!(1)
        }),
        ("impossible warmup", |d| {
            d["configuration"]["instances"][0]["config"]["regions"]["ema"]["params"]["periods"] =
                json!([CAPACITY + 1])
        }),
        ("self subscription", |d| {
            d["contexts"][0]["producer"] = json!("follower");
            d["contexts"][0]["output"] = json!("ema.3");
            repin(d, "contexts");
        }),
        ("injected capability", |d| {
            d["capabilities"] = json!(["model.linear"])
        }),
        ("positional anchor", |d| {
            d["anchors"][0] = json!(["leader", "fibonacci", "1", "4"])
        }),
        ("noncanonical sequence", |d| {
            d["anchors"][0]["to"] = json!("04")
        }),
        ("oversized group", |d| {
            let member = d["configuration"]["instances"][0].clone();
            d["configuration"]["instances"] = json!(vec![member; 17]);
        }),
        ("model pin", |d| d["models"][0]["bias"] = json!(2.0)),
        ("context pin", |d| {
            d["contexts"][0]["output"] = json!("ema.2")
        }),
        ("duplicate model", |d| {
            let duplicate = d["models"][0].clone();
            d["models"].as_array_mut().unwrap().push(duplicate);
        }),
        ("duplicate context", |d| {
            let duplicate = d["contexts"][0].clone();
            d["contexts"].as_array_mut().unwrap().push(duplicate);
        }),
        ("duplicate anchor", |d| {
            let duplicate = d["anchors"][0].clone();
            d["anchors"].as_array_mut().unwrap().push(duplicate);
        }),
        ("reversed anchor", |d| d["anchors"][0]["from"] = json!("4")),
        ("zero anchor", |d| d["anchors"][0]["from"] = json!("0")),
        ("missing anchor", |d| d["anchors"] = json!([])),
        ("extra anchor", |d| {
            d["anchors"].as_array_mut().unwrap().push(json!({
                "instance":"follower", "region":"fibonacci", "from":"1", "to":"3"
            }));
        }),
        ("missing model", |d| d["models"] = json!([])),
        ("missing context", |d| d["contexts"] = json!([])),
        ("extra model", |d| {
            let mut extra = d["models"][0].clone();
            extra["reference"] = json!("extra@1.0.0");
            d["models"].as_array_mut().unwrap().push(extra);
        }),
        ("extra context", |d| {
            let mut extra = d["contexts"][0].clone();
            extra["reference"] = json!("extra@1.0.0");
            d["contexts"].as_array_mut().unwrap().push(extra);
        }),
        ("duplicate feature", |d| {
            d["models"][0]["features"] = json!(["ema.3", "ema.3"]);
            repin(d, "models");
        }),
        ("unknown feature in first position", |d| {
            d["models"][0]["features"] = json!(["ema.unknown", "ema.3"]);
            repin(d, "models");
        }),
        ("unknown feature in second position", |d| {
            d["models"][0]["features"] = json!(["ema.3", "ema.unknown"]);
            repin(d, "models");
        }),
        ("model scope after repin", |d| {
            d["models"][0]["series"] = json!("other.series");
            repin(d, "models");
        }),
        ("stale feature after repin", |d| {
            d["models"][0]["input_contract"]["features"][1]["producer"]["period"] = json!(2);
            repin(d, "models");
        }),
    ];

    for (name, mutate) in cases {
        let before = state(&graph);
        let mut doc = candidate();
        mutate(&mut doc);
        let error = graph.prepare(1, &bytes(&doc)).expect_err(name);
        let reason = match *name {
            "ui only" => Some("candidate has no group analysis change"),
            "impossible warmup" => Some("warmup exceeds history capacity"),
            "self subscription" => Some("self-subscription"),
            "oversized group" => Some("instance limit exceeded"),
            "duplicate feature" | "model scope after repin" => {
                Some("invalid model scope or features")
            }
            "unknown feature in first position" | "unknown feature in second position" => {
                Some("unknown feature")
            }
            "stale feature after repin" => Some("feature lineage mismatch"),
            _ => None,
        };
        if let Some(reason) = reason {
            assert!(error.to_string().contains(reason), "{name}: {error}");
        }
        assert!(graph.preparation().is_none(), "{name}");
        assert_eq!(state(&graph), before, "{name}");
    }
    push(&mut graph, 5);
    push(&mut baseline, 5);
    assert_eq!(state(&graph), state(&baseline));
}

#[test]
fn unbindable_model_lineage_is_rejected_after_context_repin() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let mut graph = open(&registry, &bindings, CAPABILITIES, GROUP, BUDGET).unwrap();
    let before = state(&graph);
    let mut doc = candidate();
    // Both concrete estimates now take the other's output as a feature.
    doc["contexts"][0]["output"] = json!("estimate");
    repin(&mut doc, "contexts");
    let leader = &mut doc["configuration"]["instances"][0];
    leader["model_refs"] = json!(["back@1.0.0"]);
    leader["bindings"] = json!({"reverse": "consumer@1.0.0"});
    leader["config"]["operations"] = json!([{"op":"add", "id":"peer",
        "value":{"definition":"region.context@1.0.0", "bindings":{"context":"reverse"}}}]);
    let mut model = doc["models"][0].clone();
    model["instance"] = json!("leader");
    model["features"] = json!(["ema.2", "context.peer"]);
    model["reference"] = json!("back@1.0.0");
    let link = json!({"reference":"consumer@1.0.0","producer":"follower","output":"estimate"});
    for (kind, item) in [("models", model), ("contexts", link)] {
        let key = item["reference"].as_str().unwrap();
        doc["configuration"]["lockfile"][kind][key] =
            json!(terminal_config::content_hash(&item).unwrap());
        doc[kind].as_array_mut().unwrap().push(item);
    }
    let error = graph.prepare(1, &bytes(&doc)).unwrap_err();
    // Both models now have stale feature contracts, so lineage rejects this
    // candidate before it can reach graph scheduling.
    assert!(
        error.to_string().contains("feature lineage mismatch"),
        "{error}"
    );
    assert!(graph.preparation().is_none());
    assert_eq!(state(&graph), before);
}

#[test]
fn capability_and_exact_single_and_dual_budgets_are_enforced() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let error = match open(&registry, &bindings, &[], GROUP, BUDGET) {
        Ok(_) => panic!("missing capability was accepted"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("MissingCapability"), "{error}");
    let next = bytes(&candidate());
    let mut generous = open(&registry, &bindings, CAPABILITIES, GROUP, BUDGET).unwrap();
    let single = generous.allocated_bytes();
    assert!(single > 0);
    assert!(open(&registry, &bindings, CAPABILITIES, GROUP, single - 1).is_err());
    assert!(open(&registry, &bindings, CAPABILITIES, GROUP, single).is_ok());

    let active = format!("{:?}", generous.group().unwrap());
    generous.prepare(1, &next).unwrap();
    let staged = generous.preparation().unwrap();
    assert_eq!(staged.generation, 2);
    assert_ne!(format!("{:?}", staged.group.unwrap()), active);
    assert_eq!(format!("{:?}", generous.group().unwrap()), active);
    let dual = generous.allocated_bytes();
    assert!(dual > single);
    let reader = generous.snapshot().values.to_vec().into_boxed_slice();
    let held = std::mem::size_of_val(&*reader);
    let with_reader = |limit| {
        let admission = Admission {
            retained_snapshot_bytes: held,
            ..Admission::new(limit)
        };
        open(
            &registry,
            &bindings,
            CAPABILITIES,
            GROUP,
            admission.remaining().unwrap(),
        )
        .unwrap()
    };
    let mut below = with_reader(dual + held - 1);
    push(&mut below, 1);
    let before = state(&below);
    assert!(below.prepare(1, &next).is_err());
    assert!(below.preparation().is_none());
    assert_eq!(state(&below), before);
    push(&mut below, 2);
    assert_eq!(below.snapshot().context.unwrap().sequence, 2);
    let mut exact = with_reader(dual + held);
    exact.prepare(1, &next).unwrap();
    assert_eq!(exact.allocated_bytes(), dual);
    assert_eq!(&*reader, generous.snapshot().values);
}

#[test]
fn skipped_anchor_sequence_does_not_use_input_ordinal() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let mut graph = open(&registry, &bindings, CAPABILITIES, GROUP, BUDGET).unwrap();
    for sequence in [1, 2, 4, 5] {
        push(&mut graph, sequence);
    }
    assert_eq!(output(&graph, "leader", "fib.fibonacci.0"), Value::Missing);
    assert_eq!(output(&graph, "follower", "context.peer"), Value::Missing);
    assert_eq!(output(&graph, "follower", "estimate"), Value::Missing);
}

#[test]
fn two_series_share_a_close_step_and_keep_advancing_at_equal_prices() {
    let registry = registry().unwrap();
    let sber = series();
    let mut gazp = series();
    gazp.shape.instrument.code = Label::new("GAZP").unwrap();
    let mut doc: Json = serde_json::from_slice(GROUP).unwrap();
    let leader = &mut doc["configuration"]["instances"][0];
    leader["instrument"] = json!("GAZP");
    leader["series_ref"] = json!("demo.gazp.daily");
    doc["configuration"]["instances"][1]["model_refs"] = json!(["fair@13.0.0"]);
    doc["models"][0]["reference"] = json!("fair@13.0.0");
    doc["models"][0]["input_contract"]["features"][0]["producer"]["input"]["series"] =
        json!("demo.gazp.daily");
    doc["models"][0]["input_contract"]["features"][0]["producer"]["input"]["key"] =
        json!(gazp.key());
    let hash = terminal_config::content_hash(&doc["models"][0]).unwrap();
    doc["configuration"]["lockfile"]["models"] = json!({"fair@13.0.0": hash});
    let mut other = binding(&gazp);
    other.input = "demo.gazp.daily";
    // Registration is intentionally reversed relative to the lexical input order.
    let bindings = [binding(&sber), other];
    let mut different_calendar = gazp.clone();
    different_calendar.shape.calendar.as_mut().unwrap().version += 1;
    for different in [
        SeriesBinding {
            series: &different_calendar,
            ..other
        },
        SeriesBinding {
            time_policy: "late/v1",
            ..other
        },
    ] {
        assert!(open(
            &registry,
            &[binding(&sber), different],
            CAPABILITIES,
            &bytes(&doc),
            BUDGET
        )
        .is_err());
    }
    let mut graph = open(&registry, &bindings, CAPABILITIES, &bytes(&doc), BUDGET).unwrap();
    let bar = graph.trigger_id("bar").unwrap();
    for i in 1..=4 {
        graph
            .push(
                bar,
                i,
                100 + i as i64,
                i + 5,
                &[Value::I64(400), Value::I64(100)],
            )
            .unwrap();
        let ctx = graph.snapshot().context.unwrap();
        assert_eq!(
            (ctx.sequence, ctx.time, ctx.revision),
            (i, 100 + i as i64, i + 5)
        );
        assert_eq!(
            output(&graph, "follower", "estimate"),
            if i < 3 {
                Value::Missing
            } else {
                Value::F64(176.0)
            }
        );
    }
    assert_eq!(output(&graph, "leader", "ema.2"), Value::F64(400.0));
    assert_eq!(output(&graph, "follower", "ema.3"), Value::F64(100.0));
    let before = state(&graph);
    assert!(graph.push(bar, 5, 105, 10, &[Value::I64(400)]).is_err());
    assert_eq!(state(&graph), before);
}

#[test]
fn overflowing_candidate_cannot_publish_or_poison_the_live_model() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let mut graph = open(&registry, &bindings, CAPABILITIES, GROUP, BUDGET).unwrap();
    for sequence in 1..=4 {
        push(&mut graph, sequence);
    }
    let before = state(&graph);
    let mut doc = candidate();
    doc["configuration"]["instances"][1]["model_refs"] = json!(["fair@12.0.0"]);
    doc["models"][0]["reference"] = json!("fair@12.0.0");
    doc["configuration"]["lockfile"]["models"] = json!({});
    doc["models"][0]["weights"][0] = json!(f64::MAX);
    repin(&mut doc, "models");
    graph.prepare(1, &bytes(&doc)).unwrap();
    assert_eq!(graph.catch_up(3).unwrap(), 1);
    assert!(graph.catch_up(1).is_err());
    assert!(graph.preparation().is_none());
    assert_eq!(state(&graph), before);
    push(&mut graph, 5);
    assert_eq!(graph.snapshot().context.unwrap().sequence, 5);
}
