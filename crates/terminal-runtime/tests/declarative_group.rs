//! Guard: group composition, atomic activation and durable rollback (round 17).
//! Run: cargo test -p terminal-runtime --test declarative_group
//! Dependencies: workspace Cargo.lock; OS/runtime: host Rust and SQLite.

use serde_json::{json, Value as Json};
use std::{collections::BTreeMap, sync::mpsc, thread};
use terminal_analytics::group::{AnchorFactory, LinearFactory};
use terminal_application::journal::Journal;
use terminal_domain::identity::Label;
use terminal_graph::{
    BoundIdentity, EmaFactory, Factory, Mode, ModuleManifest, NodeContract, Parameter,
    PreparedKernel, Registry, SeriesBinding, Value,
};
use terminal_runtime::declarative::{registry, BoundGraph, Group, RecordedGraph};
use terminal_storage::SqliteJournal;

#[path = "support/fault.rs"]
mod fault;
#[path = "support/group.rs"]
mod fixture;
use fault::FailOne;
use fixture::{binding, output, series, BUDGET, CAPABILITIES, GROUP};

const CAPACITY: usize = 512;

fn second_document() -> Vec<u8> {
    let mut doc: Json = serde_json::from_slice(GROUP).unwrap();
    doc["generation"] = json!("2");
    for instance in doc["configuration"]["instances"].as_array_mut().unwrap() {
        instance["revision"] = json!(2);
        if instance["id"] == "follower" {
            instance["config"]["regions"]["ema"]["params"]["periods"] = json!([4]);
            instance["model_refs"] = json!(["fair@4.0.0"]);
        }
    }
    doc["anchors"][0]["from"] = json!("2");
    doc["anchors"][0]["to"] = json!("4");
    let model = &mut doc["models"][0];
    model["reference"] = json!("fair@4.0.0");
    model["features"] = json!(["ema.4", "context.peer"]);
    let contract = model["input_contract"]["features"].as_array_mut().unwrap();
    contract.swap(0, 1);
    contract[0]["name"] = json!("ema.4");
    contract[0]["producer"]["period"] = json!(4);
    contract[1]["producer"]["from"] = json!("2");
    contract[1]["producer"]["to"] = json!("4");
    model["weights"] = json!([0.5, 0.25]);
    model["bias"] = json!(2.0);
    let hash = terminal_config::content_hash(model).unwrap();
    doc["configuration"]["lockfile"]["models"] = json!({"fair@4.0.0": hash});
    serde_json::to_vec(&doc).unwrap()
}

fn open<'a>(
    registry: &'a Registry,
    bindings: &'a [SeriesBinding<'a>],
    document: &[u8],
) -> BoundGraph<'a> {
    BoundGraph::open(
        registry,
        BoundIdentity {
            namespace: "demo",
            instance: "desk",
        },
        bindings,
        CAPABILITIES,
        document,
        CAPACITY,
        BUDGET,
    )
    .unwrap()
}

fn push(graph: &mut RecordedGraph<'_>, sequence: u64) {
    let trigger = graph.graph().unwrap().trigger_id("bar").unwrap();
    graph
        .push(
            trigger,
            sequence,
            sequence as i64,
            1,
            &[Value::I64(10_000 + 4 * sequence as i64)],
        )
        .unwrap();
}

fn strings(values: &[Box<str>]) -> Vec<&str> {
    values.iter().map(AsRef::as_ref).collect()
}

#[test]
fn feature_lineage_rejects_stale_rehashed_and_different_registered_producers() {
    struct HistoricalEma;
    impl Factory for HistoricalEma {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest {
                state_version: 1,
                build: "historical.ema.v1",
                ..EmaFactory.manifest()
            }
        }
        fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
            EmaFactory.describe(parameters)
        }
        fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
            EmaFactory.prepare(parameters)
        }
    }

    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let original: Json = serde_json::from_slice(GROUP).unwrap();
    let compile = |registry: &Registry, doc: &Json| {
        BoundGraph::open(
            registry,
            BoundIdentity {
                namespace: "demo",
                instance: "desk",
            },
            &bindings,
            CAPABILITIES,
            &serde_json::to_vec(doc).unwrap(),
            CAPACITY,
            BUDGET,
        )
        .map(|_| ())
    };
    assert!(compile(&registry, &original).is_ok());
    type Edit = fn(&mut Json);
    let changes: &[Edit] = &[
        |d| {
            d["models"][0]["input_contract"]["features"][1]["producer"]["module"]["build"] =
                json!("historical.ema.v1")
        },
        |d| d["models"][0]["input_contract"]["features"][1]["producer"]["period"] = json!(4),
        |d| {
            d["models"][0]["input_contract"]["features"][1]["producer"]["input"]["time_policy"] =
                json!("later/v1")
        },
        |d| d["models"][0]["input_contract"]["features"][0]["producer"]["to"] = json!("4"),
        |d| d["anchors"][0]["to"] = json!("4"),
        |d| {
            d["configuration"]["instances"][0]["config"]["regions"]["fibonacci"]["params"]
                ["ratios"] = json!([0.25])
        },
        |d| {
            d["models"][0]["input_contract"]["features"][0]["producer"]["ratio_bits"] =
                json!(0.25_f64.to_bits().to_string())
        },
        |d| {
            d["models"][0]["input_contract"]["features"][0]["producer"]["ratio_bits"] =
                json!("04602678819172646912")
        },
        |d| d["models"][0]["input_contract"]["features"][0]["producer"]["ratio_bits"] = json!(0.5),
        |d| d["models"][0]["features"] = json!(["ema.3", "context.peer"]),
    ];
    for edit in changes {
        let mut stale = original.clone();
        edit(&mut stale);
        let hash = terminal_config::content_hash(&stale["models"][0]).unwrap();
        stale["configuration"]["lockfile"]["models"]["fair@3.0.0"] = json!(hash);
        assert!(compile(&registry, &stale).is_err());
    }
    let later = [SeriesBinding {
        time_policy: "later/v1",
        ..binding(&series)
    }];
    assert!(BoundGraph::open(
        &registry,
        BoundIdentity {
            namespace: "demo",
            instance: "desk",
        },
        &later,
        CAPABILITIES,
        GROUP,
        CAPACITY,
        BUDGET,
    )
    .is_err());
    let mut legacy = original.clone();
    legacy["models"][0]
        .as_object_mut()
        .unwrap()
        .remove("input_contract");
    legacy["models"][0]["reference"] = json!("fair@1.0.0");
    legacy["configuration"]["instances"][1]["model_refs"] = json!(["fair@1.0.0"]);
    let hash = terminal_config::content_hash(&legacy["models"][0]).unwrap();
    assert_eq!(hash, "fnv1a128:4bc0c9c817049377ac3820536ea94846");
    legacy["configuration"]["lockfile"]["models"] = json!({"fair@1.0.0": hash});
    assert!(compile(&registry, &legacy).is_err());

    let mut historical = Registry::new();
    historical.register(HistoricalEma).unwrap();
    historical.register(AnchorFactory).unwrap();
    historical.register(LinearFactory).unwrap();
    assert!(compile(&historical, &original).is_err());
    let mut newly_authored = original;
    newly_authored["models"][0]["reference"] = json!("fair@14.0.0");
    newly_authored["configuration"]["instances"][1]["model_refs"] = json!(["fair@14.0.0"]);
    let module =
        &mut newly_authored["models"][0]["input_contract"]["features"][1]["producer"]["module"];
    module["state_version"] = json!(1);
    module["build"] = json!("historical.ema.v1");
    let hash = terminal_config::content_hash(&newly_authored["models"][0]).unwrap();
    newly_authored["configuration"]["lockfile"]["models"] = json!({"fair@14.0.0": hash});
    assert!(compile(&historical, &newly_authored).is_ok());
}

#[test]
fn ferro_ema_fixture_keeps_the_new_large_integer_seed_lineage() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let mut graph = open(&registry, &bindings, GROUP);
    let trigger = graph.trigger_id("bar").unwrap();
    for (index, close) in [
        9_007_199_254_740_973,
        9_007_199_254_740_974,
        9_007_199_254_740_978,
    ]
    .into_iter()
    .enumerate()
    {
        let sequence = index as u64 + 1;
        graph
            .push(trigger, sequence, sequence as i64, 1, &[Value::I64(close)])
            .unwrap();
    }
    assert_eq!(
        output(&graph, "follower", "ema.3"),
        Value::F64(9_007_199_254_740_976.0)
    );
    assert_eq!(
        output(&graph, "follower", "estimate"),
        Value::F64(9_007_199_254_740_977.0)
    );
    let historical_prediction =
        9_007_199_254_740_976.0 * 0.25 + 9_007_199_254_740_975.0 * 0.75 + 1.0;
    assert_eq!(historical_prediction, 9_007_199_254_740_976.0);
}

fn check_group(group: &Group, new: bool) {
    let [follower, leader] = &*group.members else {
        panic!("expected exactly follower, leader");
    };
    assert_eq!((&*follower.id, &*leader.id), ("follower", "leader"));
    for member in &*group.members {
        assert_eq!(&*member.series, "demo.sber.daily");
        assert!(member.semantic_hash.starts_with("fnv1a128:"));
    }
    assert_eq!(
        strings(&follower.models),
        [if new { "fair@4.0.0" } else { "fair@3.0.0" }]
    );
    assert!(leader.models.is_empty());
    assert_eq!(
        strings(&follower.outputs),
        [
            "context.peer",
            if new { "ema.4" } else { "ema.3" },
            "estimate"
        ]
    );
    assert_eq!(strings(&leader.outputs), ["ema.2", "fib.fibonacci.0"]);
}

#[test]
fn recovery_inputs_follow_active_group_and_replay_uses_normal_ingress() {
    let registry = registry().unwrap();
    let sber = series();
    let mut gazp = series();
    gazp.shape.instrument.code = Label::new("GAZP").unwrap();
    let bindings = [
        SeriesBinding {
            input: "demo.gazp.daily",
            ..binding(&gazp)
        },
        binding(&sber),
    ];
    let add_third = |mut doc: Json, period| {
        let mut third = doc["configuration"]["instances"][0].clone();
        third["id"] = json!("third");
        third["instrument"] = json!("GAZP");
        third["series_ref"] = json!("demo.gazp.daily");
        third["config"]["regions"]["ema"]["params"]["periods"] = json!([period]);
        third["config"]["regions"]["fibonacci"]["enabled"] = json!(false);
        doc["configuration"]["instances"]
            .as_array_mut()
            .unwrap()
            .push(third);
        serde_json::to_vec(&doc).unwrap()
    };
    let first = add_third(serde_json::from_slice(GROUP).unwrap(), 7);
    let mut next: Json = serde_json::from_slice(&second_document()).unwrap();
    next["configuration"]["instances"][0]["config"]["regions"]["ema"]["params"]["periods"] =
        json!([5]);
    let second = add_third(next, 2);
    let mut graph = open(&registry, &bindings, &first);
    let requirements = |group: &Group| {
        group
            .recovery_inputs()
            .map(|(key, bars)| (key.to_owned(), bars))
            .collect::<BTreeMap<_, _>>()
    };
    let old = BTreeMap::from([
        ("demo.gazp.daily".to_owned(), 7),
        ("demo.sber.daily".to_owned(), 3),
    ]);
    let new = BTreeMap::from([
        ("demo.gazp.daily".to_owned(), 2),
        ("demo.sber.daily".to_owned(), 5),
    ]);
    assert_eq!(graph.group().unwrap().recovery_inputs().count(), 2);
    assert_eq!(requirements(graph.group().unwrap()), old);
    let serialized = serde_json::to_value(graph.group().unwrap()).unwrap();
    assert!(serialized["members"]
        .as_array()
        .unwrap()
        .iter()
        .all(|member| {
            member.as_object().unwrap().len() == 5 && member.get("warmup_events").is_none()
        }));
    let trigger = graph.trigger_id("bar").unwrap();
    graph
        .replay_step(trigger, 1, 1, 1, &[Value::I64(20_000), Value::I64(10_000)])
        .unwrap();
    assert_eq!(graph.snapshot().context.unwrap().mode, Mode::Replay);
    assert!(graph
        .replay_step(trigger, 1, 1, 1, &[Value::I64(20_000), Value::I64(10_000)])
        .is_err());
    graph.prepare(1, &second).unwrap();
    assert_eq!(requirements(graph.group().unwrap()), old);
    assert_eq!(
        requirements(graph.preparation().unwrap().group.unwrap()),
        new
    );
    assert_eq!(graph.catch_up(1).unwrap(), 0);
    graph.activate(1).unwrap();
    assert_eq!(requirements(graph.group().unwrap()), new);
    graph.prepare_rollback(2).unwrap();
    assert_eq!(requirements(graph.group().unwrap()), new);
    assert_eq!(
        requirements(graph.preparation().unwrap().group.unwrap()),
        old
    );
    assert_eq!(graph.catch_up(1).unwrap(), 0);
    graph.activate(2).unwrap();
    assert_eq!(requirements(graph.group().unwrap()), old);
}

#[test]
fn recovery_inputs_use_compiled_factory_declarations() {
    struct WiderEma;
    impl Factory for WiderEma {
        fn manifest(&self) -> ModuleManifest {
            EmaFactory.manifest()
        }

        fn describe(&self, parameters: &[Parameter<'_>]) -> Result<NodeContract, String> {
            let mut contract = EmaFactory.describe(parameters)?;
            contract.warmup_events += 11;
            Ok(contract)
        }

        fn prepare(&self, parameters: &[Parameter<'_>]) -> Result<PreparedKernel, String> {
            EmaFactory.prepare(parameters)
        }
    }

    let mut registry = Registry::new();
    registry.register(WiderEma).unwrap();
    registry.register(AnchorFactory).unwrap();
    registry.register(LinearFactory).unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let graph = open(&registry, &bindings, GROUP);
    assert_eq!(graph.warmup_events(), 14);
    assert_eq!(
        graph.group().unwrap().recovery_inputs().collect::<Vec<_>>(),
        [("demo.sber.daily", 14)]
    );
}

#[test]
fn declared_warmup_does_not_prove_anchor_readiness() {
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let mut doc: Json = serde_json::from_slice(GROUP).unwrap();
    doc["configuration"]["instances"][1]["config"]["regions"]["ema"]["params"]["periods"] =
        json!([2]);
    doc["models"][0]["features"][1] = json!("ema.2");
    doc["models"][0]["reference"] = json!("fair@9.0.0");
    doc["models"][0]["input_contract"]["features"][1]["name"] = json!("ema.2");
    doc["models"][0]["input_contract"]["features"][1]["producer"]["period"] = json!(2);
    doc["configuration"]["instances"][1]["model_refs"] = json!(["fair@9.0.0"]);
    let hash = terminal_config::content_hash(&doc["models"][0]).unwrap();
    doc["configuration"]["lockfile"]["models"] = json!({"fair@9.0.0": hash});
    let bytes = serde_json::to_vec(&doc).unwrap();
    let mut complete = open(&registry, &bindings, &bytes);
    assert_eq!(
        complete
            .group()
            .unwrap()
            .recovery_inputs()
            .collect::<Vec<_>>(),
        [("demo.sber.daily", 2)]
    );
    let trigger = complete.trigger_id("bar").unwrap();
    for sequence in 1..=2 {
        complete
            .replay_step(trigger, sequence, sequence as i64, 1, &[Value::I64(100)])
            .unwrap();
    }
    assert_eq!(
        output(&complete, "leader", "fib.fibonacci.0"),
        Value::Missing
    );
    complete
        .replay_step(trigger, 3, 3, 1, &[Value::I64(110)])
        .unwrap();
    assert_eq!(
        output(&complete, "leader", "fib.fibonacci.0"),
        Value::F64(105.0)
    );

    let mut missing = open(&registry, &bindings, &bytes);
    let trigger = missing.trigger_id("bar").unwrap();
    for sequence in [1, 2, 4, 5] {
        missing
            .replay_step(trigger, sequence, sequence as i64, 1, &[Value::I64(100)])
            .unwrap();
    }
    assert_eq!(
        output(&missing, "leader", "fib.fibonacci.0"),
        Value::Missing
    );
}

// For close(n)=10000+4n, seeded EMA(p)=10000+4n-2(p-1).
// The two 50% anchors are 10008 (1..3) and 10012 (2..4).
fn check_values(graph: &BoundGraph<'_>, n: u64, new: bool, mode: Mode) {
    let snapshot = graph.snapshot();
    let context = snapshot.context.unwrap();
    assert_eq!(
        (context.sequence, context.generation, context.mode),
        (n, graph.generation(), mode)
    );
    assert!(snapshot.events.is_empty());
    assert_eq!(snapshot.values.len(), 5);
    let fib = if new { 10_012.0 } else { 10_008.0 };
    let to = if new { 4 } else { 3 };
    let period = if new { 4 } else { 3 };
    let anchored = n >= to;
    let ema = (n >= period).then_some(10_000.0 + 4.0 * n as f64 - 2.0 * (period - 1) as f64);
    let expected_fib = if anchored {
        Value::F64(fib)
    } else {
        Value::Missing
    };
    assert_eq!(output(graph, "leader", "fib.fibonacci.0"), expected_fib);
    assert_eq!(output(graph, "follower", "context.peer"), expected_fib);
    assert_eq!(
        output(graph, "leader", "ema.2"),
        if n >= 2 {
            Value::F64(10_000.0 + 4.0 * n as f64 - 2.0)
        } else {
            Value::Missing
        }
    );
    assert_eq!(
        output(graph, "follower", if new { "ema.4" } else { "ema.3" }),
        ema.map(Value::F64).unwrap_or(Value::Missing)
    );
    let estimate = ema.filter(|_| anchored).map(|ema| {
        if new {
            ema * 0.5 + fib * 0.25 + 2.0
        } else {
            fib * 0.25 + ema * 0.75 + 1.0
        }
    });
    assert_eq!(
        output(graph, "follower", "estimate"),
        estimate.map(Value::F64).unwrap_or(Value::Missing)
    );
}

#[test]
fn failed_group_activation_is_atomic_and_reopen_uses_durable_record() {
    const STREAM: &str = "graph.v1:4:demo:desk";
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let second = second_document();
    let initial = || open(&registry, &bindings, GROUP);
    let old = initial();
    let new = open(&registry, &bindings, &second);

    // Both definitions require the model privilege; neither may be reopened
    // by silently dropping the capability check.
    for document in [GROUP, second.as_slice()] {
        assert!(BoundGraph::open(
            &registry,
            BoundIdentity {
                namespace: "demo",
                instance: "desk",
            },
            &bindings,
            &[],
            document,
            CAPACITY,
            BUDGET,
        )
        .is_err());
    }

    for persisted in [false, true] {
        let journal = FailOne::new();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        for n in 1..=8 {
            push(&mut graph, n);
        }
        let active = graph.graph().unwrap();
        check_group(active.group().unwrap(), false);
        check_values(active, 8, false, Mode::Live);
        assert_eq!(active.group(), old.group());
        let values = active.snapshot().values.to_vec();
        let context = active.snapshot().context;
        let receipt = active.last_activation();
        assert_eq!(receipt, None);
        let old_hash = active.plan_hash();
        let trigger = active.trigger_id("bar").unwrap();

        graph.prepare(1, &second).unwrap();
        let pre = graph.graph().unwrap().preparation().unwrap();
        assert_eq!((pre.generation, pre.outputs, pre.through), (2, 5, Some(8)));
        assert_eq!(pre.group, new.group());
        assert_eq!(pre.plan_hash, new.plan_hash());
        while graph.catch_up(3).unwrap() != 0 {}
        assert_eq!(journal.cursor(STREAM).unwrap(), 9);
        journal.fail_next(persisted);
        assert!(graph.activate(1).is_err());

        let active = graph.graph().unwrap();
        assert_eq!(active.generation(), 1);
        assert_eq!(active.plan_hash(), old_hash);
        assert_eq!(active.snapshot().context, context);
        assert_eq!(active.snapshot().values, values.as_slice());
        assert!(active.snapshot().events.is_empty());
        assert_eq!(active.group(), old.group());
        assert_eq!(active.last_activation(), receipt);
        check_group(active.group().unwrap(), false);
        check_values(active, 8, false, Mode::Live);

        assert!(graph.push(trigger, 9, 9, 1, &[Value::I64(10_036)]).is_err());
        assert!(graph.activate(1).is_err());
        assert!(graph.prepare(1, &second).is_err());
        assert!(graph.prepare_rollback(1).is_err());
        assert!(graph.catch_up(1).is_err());
        drop(graph);

        assert_eq!(journal.cursor(STREAM).unwrap(), 9 + u64::from(persisted));
        let recovered = RecordedGraph::open(&journal, initial()).unwrap();
        let active = recovered.graph().unwrap();
        assert_eq!(active.generation(), if persisted { 2 } else { 1 });
        assert_eq!(
            active.group(),
            if persisted { new.group() } else { old.group() }
        );
        assert_eq!(
            active.plan_hash(),
            if persisted { new.plan_hash() } else { old_hash }
        );
        assert!(active.preparation().is_none());
        check_group(active.group().unwrap(), persisted);
        check_values(active, 8, persisted, Mode::Replay);
        if persisted {
            let activation = active.last_activation().unwrap();
            assert_eq!(
                (
                    activation.previous,
                    activation.generation,
                    activation.through
                ),
                (1, 2, Some(8))
            );
            assert_eq!(activation.plan_hash, new.plan_hash());
        } else {
            assert_eq!(active.last_activation(), receipt);
        }
        assert_eq!(journal.cursor(STREAM).unwrap(), 9 + u64::from(persisted));
    }
}

#[test]
fn sqlite_replay_rejects_valid_alternative_model_seed() {
    const STREAM: &str = "graph.v1:4:demo:desk";
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("model-seed.sqlite");
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];

    // Serialize all variants the same way, so formatting alone cannot explain
    // rejection of a changed model definition.
    let original: Json = serde_json::from_slice(GROUP).unwrap();
    let initial = serde_json::to_vec(&original).unwrap();
    let mut weights = original.clone();
    weights["models"][0]["weights"] = json!([0.5, 0.5]);
    weights["models"][0]["reference"] = json!("fair@11.0.0");
    weights["configuration"]["instances"][1]["model_refs"] = json!(["fair@11.0.0"]);
    let hash = terminal_config::content_hash(&weights["models"][0]).unwrap();
    weights["configuration"]["lockfile"]["models"] = json!({"fair@11.0.0": hash});

    let mut version = original;
    version["models"][0]["reference"] = json!("fair@10.0.0");
    for instance in version["configuration"]["instances"]
        .as_array_mut()
        .unwrap()
    {
        if instance["id"] == "follower" {
            instance["model_refs"] = json!(["fair@10.0.0"]);
        }
    }
    let hash = terminal_config::content_hash(&version["models"][0]).unwrap();
    version["configuration"]["lockfile"]["models"] = json!({"fair@10.0.0": hash});
    let alternatives = [
        serde_json::to_vec(&weights).unwrap(),
        serde_json::to_vec(&version).unwrap(),
    ];

    let expected_values;
    let expected_records;
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut graph =
            RecordedGraph::open(&journal, open(&registry, &bindings, &initial)).unwrap();
        for n in 1..=8 {
            push(&mut graph, n);
        }
        let active = graph.graph().unwrap();
        check_values(active, 8, false, Mode::Live);
        expected_values = active.snapshot().values.to_vec();
        expected_records = journal.read(STREAM, 0, 100).unwrap();
        assert_eq!(journal.cursor(STREAM).unwrap(), 9);
    }

    // Both alternatives compile with the same owner, bindings and generation.
    // The changed weights also produce a different actual estimate.
    let mut changed = open(&registry, &bindings, &alternatives[0]);
    assert_eq!(changed.generation(), 1);
    let trigger = changed.trigger_id("bar").unwrap();
    for n in 1..=8 {
        changed
            .push(
                trigger,
                n,
                n as i64,
                1,
                &[Value::I64(10_000 + 4 * n as i64)],
            )
            .unwrap();
    }
    assert_ne!(changed.snapshot().values, expected_values.as_slice());

    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut stale: Json = serde_json::from_slice(GROUP).unwrap();
        stale["models"][0]["input_contract"]["features"][1]["producer"]["module"]["build"] =
            json!("historical.ema.v1");
        let hash = terminal_config::content_hash(&stale["models"][0]).unwrap();
        stale["configuration"]["lockfile"]["models"]["fair@3.0.0"] = json!(hash);
        assert!(BoundGraph::open(
            &registry,
            BoundIdentity {
                namespace: "demo",
                instance: "desk"
            },
            &bindings,
            CAPABILITIES,
            &serde_json::to_vec(&stale).unwrap(),
            CAPACITY,
            BUDGET,
        )
        .is_err());
        assert_eq!(journal.cursor(STREAM).unwrap(), 9);
        assert_eq!(journal.read(STREAM, 0, 100).unwrap(), expected_records);
        for document in &alternatives {
            let alternative = open(&registry, &bindings, document);
            assert_eq!(alternative.generation(), 1);
            assert!(matches!(
                RecordedGraph::open(&journal, alternative),
                Err(terminal_runtime::Error::Invalid(
                    "graph journal seed mismatch"
                ))
            ));
            assert_eq!(journal.cursor(STREAM).unwrap(), 9);
            assert_eq!(journal.read(STREAM, 0, 100).unwrap(), expected_records);
        }
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let recovered =
            RecordedGraph::open(&journal, open(&registry, &bindings, &initial)).unwrap();
        let active = recovered.graph().unwrap();
        assert_eq!(journal.cursor(STREAM).unwrap(), 9);
        assert_eq!(journal.read(STREAM, 0, 100).unwrap(), expected_records);
        assert_eq!(active.snapshot().values, expected_values.as_slice());
        check_values(active, 8, false, Mode::Replay);
    }
}

#[test]
fn group_activation_and_sqlite_rollback_replay_at_current_cursor() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("group.sqlite");
    let registry = registry().unwrap();
    let series = series();
    let bindings = [binding(&series)];
    let second = second_document();
    let initial = || open(&registry, &bindings, GROUP);
    let baseline_new = open(&registry, &bindings, &second);
    let new_hashes: Vec<String> = baseline_new
        .group()
        .unwrap()
        .members
        .iter()
        .map(|m| m.semantic_hash.to_string())
        .collect();
    let original_hashes: Vec<String>;
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        check_group(graph.graph().unwrap().group().unwrap(), false);
        assert_eq!(graph.graph().unwrap().warmup_events(), 3);
        original_hashes = graph
            .graph()
            .unwrap()
            .group()
            .unwrap()
            .members
            .iter()
            .map(|m| m.semantic_hash.to_string())
            .collect();
        for n in 1..=3 {
            push(&mut graph, n);
            check_values(graph.graph().unwrap(), n, false, Mode::Live);
        }
        let old_hash = graph.graph().unwrap().plan_hash();
        graph.prepare(1, &second).unwrap();
        let pre = graph.graph().unwrap().preparation().unwrap();
        assert_eq!((pre.owner.namespace, pre.owner.instance), ("demo", "desk"));
        assert_eq!(
            (pre.generation, pre.outputs, pre.remaining, pre.through),
            (2, 5, 3, Some(3))
        );
        assert_eq!(pre.plan_hash, baseline_new.plan_hash());
        assert_eq!(pre.warmup_events, 4);
        check_group(pre.group.unwrap(), true);
        assert!(pre
            .group
            .unwrap()
            .members
            .iter()
            .zip(&original_hashes)
            .all(|(m, hash)| &*m.semantic_hash != hash));
        check_group(graph.graph().unwrap().group().unwrap(), false);
        assert_eq!(graph.graph().unwrap().plan_hash(), old_hash);
        assert!(graph.activate(0).is_err());
        assert!(graph.activate(1).is_err());
        check_values(graph.graph().unwrap(), 3, false, Mode::Live);

        thread::scope(|scope| {
            let (request, requests) = mpsc::sync_channel::<()>(0);
            let (sender, receiver) = mpsc::sync_channel::<u64>(0);
            scope.spawn(move || {
                for n in 4..=8 {
                    requests.recv().unwrap();
                    sender.send(n).unwrap();
                }
            });
            for n in 4..=8 {
                let remaining = graph.catch_up(1).unwrap();
                request.send(()).unwrap();
                assert_eq!(receiver.recv().unwrap(), n);
                push(&mut graph, n);
                let active = graph.graph().unwrap();
                assert_eq!(active.preparation().unwrap().remaining, remaining + 1);
                assert_eq!(active.preparation().unwrap().through, Some(n));
                check_group(active.group().unwrap(), false);
                check_values(active, n, false, Mode::Live);
            }
        });
        assert!(graph.activate(1).is_err());
        while graph.catch_up(2).unwrap() != 0 {}
        assert!(graph.activate(0).is_err());
        let receipt = graph.activate(1).unwrap();
        assert_eq!(
            (receipt.previous, receipt.generation, receipt.through),
            (1, 2, Some(8))
        );
        let active = graph.graph().unwrap();
        assert!(active.preparation().is_none());
        check_group(active.group().unwrap(), true);
        assert_eq!(
            active
                .group()
                .unwrap()
                .members
                .iter()
                .map(|m| m.semantic_hash.to_string())
                .collect::<Vec<_>>(),
            new_hashes
        );
        check_values(active, 8, true, Mode::Replay);
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let mut graph = RecordedGraph::open(&journal, initial()).unwrap();
        check_group(graph.graph().unwrap().group().unwrap(), true);
        assert_eq!(
            graph
                .graph()
                .unwrap()
                .group()
                .unwrap()
                .members
                .iter()
                .map(|m| m.semantic_hash.to_string())
                .collect::<Vec<_>>(),
            new_hashes
        );
        check_values(graph.graph().unwrap(), 8, true, Mode::Replay);
        for n in 9..=10 {
            push(&mut graph, n);
            check_values(graph.graph().unwrap(), n, true, Mode::Live);
        }
        graph.prepare_rollback(2).unwrap();
        let pre = graph.graph().unwrap().preparation().unwrap();
        assert_eq!(
            (pre.generation, pre.remaining, pre.through),
            (3, 10, Some(10))
        );
        assert_eq!(pre.warmup_events, 3);
        check_group(pre.group.unwrap(), false);
        push(&mut graph, 11);
        push(&mut graph, 12);
        check_values(graph.graph().unwrap(), 12, true, Mode::Live);
        assert!(graph.activate(2).is_err());
        while graph.catch_up(3).unwrap() != 0 {}
        let receipt = graph.activate(2).unwrap();
        assert_eq!(
            (receipt.previous, receipt.generation, receipt.through),
            (2, 3, Some(12))
        );
        let active = graph.graph().unwrap();
        check_group(active.group().unwrap(), false);
        assert_eq!(
            active
                .group()
                .unwrap()
                .members
                .iter()
                .map(|m| m.semantic_hash.to_string())
                .collect::<Vec<_>>(),
            original_hashes
        );
        check_values(active, 12, false, Mode::Replay);
    }
    {
        let journal = SqliteJournal::open(&path).unwrap();
        let graph = RecordedGraph::open(&journal, initial()).unwrap();
        let active = graph.graph().unwrap();
        assert_eq!(active.generation(), 3);
        assert!(active.preparation().is_none());
        check_group(active.group().unwrap(), false);
        assert_eq!(
            active
                .group()
                .unwrap()
                .members
                .iter()
                .map(|m| m.semantic_hash.to_string())
                .collect::<Vec<_>>(),
            original_hashes
        );
        check_values(active, 12, false, Mode::Replay);
    }
}
